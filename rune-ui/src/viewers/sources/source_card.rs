//! Single source card (`SourceCard`), context level dial (`Dial`), and column bulk bar (`BulkRow`).
//!
//! Ports `crates/desktop/ui/src/components/sources/SourceCard.tsx`.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code)]

use rune::{Cursor, Cx, El, LoopSpec, col, el, row, spacer, text};

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::theme::{radius, text_px, tok, weight};
use crate::viewers::sources::origin::{
    self, LEVELS, StatusTone, fmt_tokens, level_label, origin_line, source_title, status_dot_color,
    status_word, view_origin_badge, view_origin_glyph,
};
use crate::viewers::sources::{
    clear_dial, refresh_source, remove_from_notebook, set_dial, set_dial_all,
};
use crate::wire::types::{
    AgentSource, ContextItem2, ContextLevel, ContextStatus, ItemKind, RpcComposeSource,
    SourceStatus,
};

/// Frozen seam shim for `RpcComposeSource` provenance values (see `notes/library/viewer-sources.md`).
///
/// For real notebook sources, use [`view_source`].
pub fn view(_s: &State, cx: &mut Cx<State>, source: &RpcComposeSource) -> El {
    let t = tok(cx);
    let label = match source {
        RpcComposeSource::Harvest => "harvest",
        RpcComposeSource::Model => "model",
        RpcComposeSource::User => "user",
        RpcComposeSource::Sync => "sync",
        RpcComposeSource::Dreaming => "dreaming",
    };
    row()
        .key(format!("source-provenance/{label}"))
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .padding(10.0)
        .radius(radius::SM)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .child(view_origin_badge(t, label))
        .child(
            text(label)
                .text_style(text_px(13.0, 18.0, weight::MEDIUM))
                .color(t.fg_primary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
}

/// Render a full [`AgentSource`] card matching `SourceCard.tsx`.
pub fn view_source(
    s: &State,
    cx: &mut Cx<State>,
    source: &AgentSource,
    notebook_id: Option<&str>,
    context: Option<&ContextItem2>,
    read_only: bool,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let id = source.doc.id.clone();
    let title = source_title(source);
    let (status_text, tone) = status_word(source);
    let dot_color = status_dot_color(t, tone);
    let now = now_ms();
    let meta_line = origin_line(source, now);
    let omitted = context.is_some_and(|c| c.status == ContextStatus::Omitted);
    let truncated = context.is_some_and(|c| c.status == ContextStatus::Truncated);
    let refreshing = s.viewers.sources.refresh_inflight.contains(&id);

    // ---- Row 1: origin glyph | title (multi-line safe via items_start) | status dot + word ----
    let nav_id = id.clone();
    let nav_nb = notebook_id.map(str::to_owned);
    let nav_host = host.clone();
    let title_btn = el()
        .key(format!("source-card/open/{id}"))
        .grow(1.0)
        .min_w(0.0)
        .radius(4.0)
        .px(2.0)
        .py(1.0)
        .hover_fill(t.bg_layer_1.alpha(0.7))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .role("link")
        .label(format!("Open source {title}"))
        .on_press(move |s: &mut State, tx| {
            if let Some(nb) = &nav_nb {
                s.viewers
                    .sources
                    .return_notebook
                    .insert(nav_id.clone(), nb.clone());
            }
            let path = match &nav_nb {
                Some(nb) => format!("/sources/{nav_id}?nb={nb}"),
                None => format!("/sources/{nav_id}"),
            };
            navigate_in_host(s, &nav_host, &path, tx);
        })
        .child(
            text(&title)
                .text_style(text_px(13.0, 18.0, weight::MEDIUM))
                .color(t.fg_primary)
                .wrap(),
        );

    let mut dot = el()
        .size(6.0, 6.0)
        .radius(radius::FULL)
        .fill(dot_color);
    if tone == StatusTone::Run || refreshing {
        dot = dot.looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0));
    }

    let status_label_el = if source.status == SourceStatus::Failed && !read_only {
        let retry_id = id.clone();
        el().key(format!("source-card/retry/{id}"))
            .px(4.0)
            .py(1.0)
            .radius(4.0)
            .hover_fill(t.status_danger_bg)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .role("button")
            .label("Retry ingest")
            .help("Re-fetch failed source")
            .on_press(move |s: &mut State, _tx| {
                refresh_source(s, &retry_id);
            })
            .child(
                text(&status_text)
                    .text_style(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.status_danger_fg),
            )
    } else {
        let fg = if tone == StatusTone::Fail {
            t.status_danger_fg
        } else {
            t.fg_tertiary
        };
        text(&status_text)
            .text_style(text_px(11.0, 14.0, weight::NORMAL))
            .color(fg)
    };

    let status_cluster = row()
        .items_center()
        .gap(5.0)
        .pt(2.0)
        .child(dot)
        .child(status_label_el);

    let top_row = row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .child(el().pt(1.0).child(view_origin_glyph(t, &source.origin)))
        .child(title_btn)
        .child(status_cluster);

    // ---- Row 2: origin metadata line + status/change/error pills ----
    let mut meta_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .gap(6.0);
    let mut has_meta = false;

    if !meta_line.is_empty() {
        has_meta = true;
        meta_row = meta_row.child(
            text(&meta_line)
                .text_style(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }

    if source.changed_since.is_some() {
        has_meta = true;
        if read_only {
            meta_row = meta_row.child(
                el().px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .border(1.0, t.status_warning_border)
                    .child(
                        text("changed since")
                            .text_style(text_px(10.0, 13.0, weight::MEDIUM))
                            .color(t.status_warning_fg),
                    ),
            );
        } else {
            let ref_id = id.clone();
            meta_row = meta_row.child(
                el().key(format!("source-card/changed/{id}"))
                    .px(5.0)
                    .py(1.0)
                    .radius(4.0)
                    .border(1.0, t.status_warning_border)
                    .hover_fill(t.status_warning_bg)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .role("button")
                    .label("Re-fetch changed source")
                    .on_press(move |s: &mut State, _tx| {
                        refresh_source(s, &ref_id);
                    })
                    .child(
                        text("changed since \u{00b7} re-fetch")
                            .text_style(text_px(10.0, 13.0, weight::MEDIUM))
                            .color(t.status_warning_fg),
                    ),
            );
        }
    }

    if let Some(err_msg) = source.error.as_deref().filter(|e| !e.trim().is_empty()) {
        has_meta = true;
        meta_row = meta_row.child(
            el().max_w(220.0)
                .px(5.0)
                .py(1.0)
                .radius(4.0)
                .border(1.0, t.status_danger_border)
                .fill(t.status_danger_bg)
                .help(err_msg)
                .child(
                    text(err_msg)
                        .text_style(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.status_danger_fg)
                        .truncate(),
                ),
        );
    }

    if truncated {
        has_meta = true;
        meta_row = meta_row.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .border(1.0, t.status_warning_border)
                .help("Cut to fit the first injection.")
                .child(
                    text("truncated")
                        .text_style(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.status_warning_fg),
                ),
        );
    }

    if omitted {
        has_meta = true;
        meta_row = meta_row.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .border(1.0, t.border_subtle)
                .help("Left out: the thread\u{2019}s context was full.")
                .child(
                    text("omitted")
                        .text_style(text_px(10.0, 13.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    }

    // ---- Card container ----
    let mut card = col()
        .key(format!("source-card/{id}"))
        .w_full()
        .min_w(0.0)
        .radius(radius::SM)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .padding(10.0)
        .gap(6.0);
    if omitted {
        card = card.border_dash(4.0, 3.0);
    }
    card = card.child(top_row);
    if has_meta {
        card = card.child(meta_row);
    }

    // ---- Row 3: Context dial + compact Refresh / Remove actions (when writable & in a notebook) ----
    if !read_only {
        if let Some(nb) = notebook_id {
            let level = context.map(|c| c.level).unwrap_or(ContextLevel::Summary);
            let pinned = context.is_some_and(|c| c.pinned);
            let dial_el = dial(cx, nb, &id, ItemKind::Source, level, pinned);

            let ref_id = id.clone();
            let mut ref_icon = icons::refresh_cw(12.0, t.fg_tertiary);
            if refreshing {
                ref_icon = ref_icon.looping(LoopSpec::rotation(1.0).essential(true));
            }
            let refresh_btn = el()
                .key(format!("source-card/refresh/{id}"))
                .size(20.0, 20.0)
                .radius(4.0)
                .center()
                .hover_fill(t.bg_layer_1)
                .press_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .role("button")
                .label("Re-fetch source")
                .help("Re-fetch source")
                .on_press(move |s: &mut State, _tx| {
                    refresh_source(s, &ref_id);
                })
                .child(ref_icon);

            let rm_nb = nb.to_owned();
            let rm_id = id.clone();
            let remove_btn = el()
                .key(format!("source-card/remove/{id}"))
                .size(20.0, 20.0)
                .radius(4.0)
                .center()
                .hover_fill(t.status_danger_bg)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .role("button")
                .label("Remove from notebook")
                .help("Remove from notebook")
                .on_press(move |s: &mut State, _tx| {
                    remove_from_notebook(s, &rm_nb, &rm_id);
                })
                .child(icons::x(12.0, t.fg_tertiary));

            let footer_row = row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(4.0)
                .child(dial_el)
                .child(spacer())
                .child(refresh_btn)
                .child(remove_btn);
            card = card.child(footer_row);
        }
    }

    card
}

/// 4-level segmented context dial (`off | mention | summary | full`) with pin indicator and clear action.
///
/// Mirrors `SourceCard.tsx:Dial`. Right-clicking any active pinned segment or pressing the trailing `×`
/// clears the override back to the notebook's default rule.
pub fn dial(
    cx: &Cx<State>,
    notebook_id: &str,
    item_id: &str,
    kind: ItemKind,
    level: ContextLevel,
    pinned: bool,
) -> El {
    let t = tok(cx);
    let mut group = row()
        .key(format!("dial/{notebook_id}/{item_id}"))
        .items_center()
        .gap(1.0)
        .padding(2.0)
        .radius(6.0)
        .fill(t.bg_layer_1.alpha(0.6))
        .border(1.0, t.border_subtle)
        .role("radiogroup")
        .label("Context level");

    for lv in LEVELS {
        let active = level == lv;
        let lbl = level_label(lv);
        let nb_click = notebook_id.to_owned();
        let id_click = item_id.to_owned();
        let nb_ctx = notebook_id.to_owned();
        let id_ctx = item_id.to_owned();

        let tip = if active && pinned {
            format!(
                "Pinned to {lbl}. Right-click or press \u{00d7} to return to the default rule."
            )
        } else {
            format!("Set context level to {lbl}")
        };

        let mut seg = el()
            .key(format!("dial/{notebook_id}/{item_id}/{lbl}"))
            .px(6.0)
            .py(2.0)
            .radius(4.0)
            .center()
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .role("radio")
            .checked(active)
            .label(lbl)
            .help(tip)
            .on_press(move |s: &mut State, _tx| {
                set_dial(s, &nb_click, &id_click, kind, lv);
            });

        if pinned {
            seg = seg.on_secondary_press(move |s: &mut State, _pt, _tx| {
                clear_dial(s, &nb_ctx, &id_ctx);
            });
        }

        if active {
            seg = seg.fill(t.primary);
        } else {
            seg = seg
                .hover_fill(t.bg_layer_2.alpha(0.6))
                .press_fill(t.bg_layer_2);
        }

        seg = seg.child(
            text(lbl)
                .text_style(text_px(
                    10.5,
                    14.0,
                    if active {
                        weight::SEMIBOLD
                    } else {
                        weight::NORMAL
                    },
                ))
                .color(if active {
                    t.primary_foreground
                } else {
                    t.fg_tertiary
                }),
        );

        if active && pinned {
            let pin_dot = el()
                .size(4.0, 4.0)
                .radius(radius::FULL)
                .fill(t.primary_foreground)
                .pin(Some(2.0), Some(2.0), None, None);
            seg = seg.child(pin_dot);
        }

        group = group.child(seg);
    }

    let mut wrapper = row().items_center().gap(4.0).child(group);
    if pinned {
        let nb_clear = notebook_id.to_owned();
        let id_clear = item_id.to_owned();
        let clear_btn = el()
            .key(format!("dial/clear/{notebook_id}/{item_id}"))
            .size(18.0, 18.0)
            .radius(4.0)
            .center()
            .hover_fill(t.bg_layer_1)
            .press_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .role("button")
            .label("Clear context pin")
            .help("Return to default context rule")
            .on_press(move |s: &mut State, _tx| {
                clear_dial(s, &nb_clear, &id_clear);
            })
            .child(icons::x(10.0, t.fg_tertiary));
        wrapper = wrapper.child(clear_btn);
    }
    wrapper
}

/// Column-wide bulk dial bar (`all sources: [off|mention|summary|full]   ~1.2k tokens`).
///
/// Mirrors `SourceCard.tsx:BulkRow`.
pub fn bulk_row(
    cx: &Cx<State>,
    notebook_id: &str,
    label: &str,
    kind: ItemKind,
    item_ids: &[String],
    tokens: Option<u32>,
) -> El {
    let t = tok(cx);
    let mut group = row()
        .items_center()
        .gap(1.0)
        .padding(2.0)
        .radius(6.0)
        .fill(t.bg_layer_1.alpha(0.6))
        .border(1.0, t.border_subtle);

    for lv in LEVELS {
        let lbl = level_label(lv);
        let nb = notebook_id.to_owned();
        let ids = item_ids.to_vec();
        let btn = el()
            .key(format!("bulk/{notebook_id}/{label}/{lbl}"))
            .px(5.0)
            .py(1.5)
            .radius(4.0)
            .hover_fill(t.bg_layer_2.alpha(0.6))
            .press_fill(t.bg_layer_2)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .role("button")
            .label(format!("Set {label} to {lbl}"))
            .on_press(move |s: &mut State, _tx| {
                set_dial_all(s, &nb, ids.clone(), kind, lv);
            })
            .child(
                text(lbl)
                    .text_style(text_px(10.0, 13.0, weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        group = group.child(btn);
    }

    let tok_label = match tokens {
        Some(n) => format!("~{} tokens", fmt_tokens(n)),
        None => "~\u{2014} tokens".to_string(),
    };

    row()
        .key(format!("bulk-row/{notebook_id}/{label}"))
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(6.0)
        .px(12.0)
        .py(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(6.0)
                .child(
                    text(label)
                        .text_style(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(group),
        )
        .child(
            text(tok_label)
                .text_style(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        )
}
