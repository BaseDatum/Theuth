//! Standalone source detail viewer (`/sources/:id`).
//!
//! Ports `crates/desktop/ui/src/components/sources/SourcePage.tsx` and `routes/sources_.$id.tsx`.
//!
//! Owned by lane `viewer-sources`.

#![allow(dead_code)]

use rune::{Align, Cursor, Cx, El, LoopSpec, ScrollSpec, col, el, row, spacer, text};
use rune_kit::Markdown;

use crate::app::State;
use crate::composer_meta::money::now_ms;
use crate::icons;
use crate::library::origin::clear_origin;
use crate::library::router::{ViewHost, navigate_in_host};
use crate::session::describe::format_at_ms;
use crate::theme::{radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::dropdown_menu::{
    DropdownEntry, DropdownMenuItemProps, DropdownMenuProps, dropdown_menu_item, dropdown_menu_with,
};
use crate::viewers::editor::blocks::{DocBlock, DocBlockKind, decode_blocks};
use crate::viewers::sources::origin::{
    fmt_bytes, fmt_int, fmt_mmss, is_media, origin_detail, origin_label, origin_line,
    origin_openable_url, source_title, status_dot_color, status_word, view_origin_glyph,
};
use crate::viewers::sources::{
    SourceTab, delete_source, ensure_loaded, fetch_source_markdown, notebook_title,
    promote_insight, refresh_source, remove_from_notebook, run_insight,
};
use crate::wire::types::{AgentSource, Notebook, SourceStatus};

/// Builtin insight generators matching `SourcePage.tsx:BUILTINS`.
const BUILTINS: [(&str, &str); 3] = [
    ("key_insights", "Key insights"),
    ("toc", "Table of contents"),
    ("open_questions", "Open questions"),
];

fn builtin_label(name: &str) -> Option<&'static str> {
    BUILTINS
        .iter()
        .find_map(|&(k, label)| (k == name).then_some(label))
}

/// One rendered block inside an [`InsightSection`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InsightBlock {
    Paragraph(String),
    Bullet(String),
    Numbered(String),
    Heading(String),
}

/// One `### <name> · <model> · <date>` section under `## Insights` (`SourcePage.tsx:InsightSection`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InsightSection {
    /// Block id of the `###` heading (what `insight_promote` takes).
    pub id: String,
    pub name: String,
    pub model: Option<String>,
    pub date: Option<String>,
    pub blocks: Vec<InsightBlock>,
}

/// Pure extraction from decoded Yjs [`DocBlock`]s (`SourcePage.tsx:insightSections`).
pub fn insight_sections_from_blocks(blocks: &[DocBlock]) -> Vec<InsightSection> {
    let mut out: Vec<InsightSection> = Vec::new();
    let mut inside = false;
    let mut cur: Option<InsightSection> = None;

    for b in blocks {
        if let DocBlockKind::Heading(level) = b.kind {
            if level <= 2 {
                if let Some(sec) = cur.take() {
                    out.push(sec);
                }
                inside = level == 2 && b.text.trim().eq_ignore_ascii_case("insights");
                continue;
            }
            if !inside {
                continue;
            }
            if level == 3 {
                if let Some(sec) = cur.take() {
                    out.push(sec);
                }
                let (name, model, date) = split_insight_heading(&b.text);
                cur = Some(InsightSection {
                    id: b.id.clone(),
                    name,
                    model,
                    date,
                    blocks: Vec::new(),
                });
                continue;
            }
        }
        if !inside {
            continue;
        }
        if let Some(sec) = cur.as_mut() {
            let trimmed = b.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let item = match b.kind {
                DocBlockKind::BulletListItem | DocBlockKind::CheckListItem { .. } => {
                    InsightBlock::Bullet(trimmed.to_string())
                }
                DocBlockKind::NumberedListItem => InsightBlock::Numbered(trimmed.to_string()),
                DocBlockKind::Heading(_) => InsightBlock::Heading(trimmed.to_string()),
                _ => InsightBlock::Paragraph(trimmed.to_string()),
            };
            sec.blocks.push(item);
        }
    }
    if let Some(sec) = cur {
        out.push(sec);
    }
    out
}

/// Fallback extraction from `doc_markdown` when the Yjs channel has not hydrated yet.
pub fn insight_sections_from_markdown(md: &str) -> Vec<InsightSection> {
    let mut out: Vec<InsightSection> = Vec::new();
    let mut inside = false;
    let mut cur: Option<InsightSection> = None;
    let mut idx = 0usize;

    for raw_line in md.lines() {
        let line = raw_line.trim();
        if let Some(rest) = line.strip_prefix("# ") {
            let _ = rest;
            if let Some(sec) = cur.take() {
                out.push(sec);
            }
            inside = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            if let Some(sec) = cur.take() {
                out.push(sec);
            }
            inside = rest.trim().eq_ignore_ascii_case("insights");
            continue;
        }
        if !inside {
            continue;
        }
        if let Some(rest) = line.strip_prefix("### ") {
            if let Some(sec) = cur.take() {
                out.push(sec);
            }
            let (name, model, date) = split_insight_heading(rest);
            cur = Some(InsightSection {
                id: format!("insight-{idx}"),
                name,
                model,
                date,
                blocks: Vec::new(),
            });
            idx += 1;
            continue;
        }
        let Some(sec) = cur.as_mut() else {
            continue;
        };
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            sec.blocks.push(InsightBlock::Bullet(rest.trim().to_string()));
        } else if let Some(rest) = strip_numbered_prefix(line) {
            sec.blocks.push(InsightBlock::Numbered(rest.to_string()));
        } else if let Some(rest) = line.strip_prefix("#### ") {
            sec.blocks.push(InsightBlock::Heading(rest.trim().to_string()));
        } else {
            sec.blocks.push(InsightBlock::Paragraph(line.to_string()));
        }
    }
    if let Some(sec) = cur {
        out.push(sec);
    }
    out
}

fn split_insight_heading(raw: &str) -> (String, Option<String>, Option<String>) {
    let mut parts = raw.split(" \u{00b7} ").map(str::trim);
    let name = parts.next().unwrap_or("").to_string();
    let model = parts
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let date = parts
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (name, model, date)
}

fn strip_numbered_prefix(line: &str) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > 0 && bytes.get(i) == Some(&b'.') && bytes.get(i + 1) == Some(&b' ') {
        Some(line[i + 2..].trim())
    } else {
        None
    }
}

/// Render the standalone `/sources/$id` reader page (`SourcePage.tsx` + `routes/sources_.$id.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, source_id: &str, host: &ViewHost) -> El {
    let t = tok(cx);
    let source = s.viewers.sources.sources.get(source_id);
    let source_err = s.viewers.sources.source_errors.get(source_id);
    let tab = s
        .viewers
        .sources
        .active_tab
        .get(source_id)
        .copied()
        .unwrap_or(SourceTab::Content);

    let return_nb = s.viewers.sources.return_notebook.get(source_id).cloned();
    let item_nbs = s
        .viewers
        .sources
        .item_notebooks
        .get(source_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    // Extract insight sections (prefer live Yjs blocks for exact block IDs; fallback to markdown).
    let yjs_sections: Option<Vec<InsightSection>> = crate::doc_sync::with_doc(s, source_id, |doc| {
        let blocks = decode_blocks(doc);
        insight_sections_from_blocks(&blocks)
    })
    .filter(|v| !v.is_empty());
    let sections = yjs_sections.unwrap_or_else(|| {
        s.viewers
            .sources
            .markdown_by_source
            .get(source_id)
            .map(|md| insight_sections_from_markdown(md))
            .unwrap_or_default()
    });
    let insights_count = sections
        .len()
        .max(source.map(|src| src.insights as usize).unwrap_or(0));

    // ---- Top navigation header (`h-11`, back button, glyph, title, "in N notebooks ▾") ----
    let back_btn = view_back_button(s, cx, source_id, return_nb.as_deref(), item_nbs, host);

    let title_str = if let Some(src) = source {
        source_title(src)
    } else if let Some(err) = source_err {
        err.clone()
    } else {
        "\u{2026}".to_string()
    };
    let title_color = if source.is_none() && source_err.is_some() {
        t.status_danger_fg
    } else {
        t.fg_primary
    };

    let mut header = row()
        .key(format!("source-page/hdr/{source_id}"))
        .w_full()
        .h(44.0)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(back_btn);

    if let Some(src) = source {
        header = header.child(view_origin_glyph(t, &src.origin));
    }

    header = header.child(
        text(&title_str)
            .text_style(text_sm(weight::SEMIBOLD))
            .color(title_color)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    );

    if return_nb.is_none() && !item_nbs.is_empty() {
        header = header.child(view_notebooks_chip(s, cx, source_id, item_nbs, host));
    }

    // ---- Tab bar + compact source status / refresh summary on the right ----
    let tab_bar = view_tab_bar(s, cx, source_id, tab, insights_count, source);

    // ---- Tab body ----
    let body = match tab {
        SourceTab::Content => view_content_tab(s, cx, source_id, source),
        SourceTab::Insights => view_insights_tab(
            s,
            cx,
            source_id,
            &sections,
            return_nb.as_deref(),
            host,
        ),
        SourceTab::Details => view_details_tab(
            s,
            cx,
            source_id,
            source,
            source_err,
            item_nbs,
            return_nb.as_deref(),
            host,
        ),
    };

    // ---- Delete confirmation modal (portaled when open) ----
    let delete_dlg = view_delete_dialog(
        s,
        cx,
        source_id,
        source,
        item_nbs,
        return_nb.as_deref(),
        host,
    );

    let mount_id = source_id.to_owned();
    col()
        .key(format!("source-page/{source_id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.bg_page)
        .on_mount(move |s: &mut State, tx| {
            ensure_loaded(s, &mount_id);
            crate::doc_sync::ensure_open(s, &mount_id, tx);
        })
        .child(header)
        .child(tab_bar)
        .child(body)
        .child(delete_dlg)
}

fn view_back_button(
    s: &State,
    cx: &Cx<State>,
    source_id: &str,
    return_nb: Option<&str>,
    item_nbs: &[Notebook],
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let (label, target, clears_origin) = if let Some(nb) = return_nb {
        let lbl = match notebook_title(s, nb) {
            Some(name) => format!("Back to {name}"),
            None => "Back to notebook".to_string(),
        };
        (lbl, format!("/notebooks/{nb}"), false)
    } else if let Some(orig) = &s.library.origin {
        (format!("Back to {}", orig.label), orig.path.clone(), true)
    } else if item_nbs.len() == 1 {
        let nb = &item_nbs[0];
        let name = if nb.doc.title.trim().is_empty() {
            "notebook".to_string()
        } else {
            nb.doc.title.clone()
        };
        (format!("Back to {name}"), format!("/notebooks/{}", nb.doc.id), false)
    } else {
        ("Back to notebooks".to_string(), "/notebooks".to_string(), false)
    };

    let nav_host = host.clone();
    button_with(
        cx,
        ButtonContent::Children(vec![
            icons::arrow_left(13.0, t.fg_secondary),
            text(&label)
                .text_style(text_xs(weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        ]),
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .key(format!("source-page/back/{source_id}"))
            .has_svg(true)
            .a11y_label(label.clone()),
    )
    .max_w(220.0)
    .on_press(move |s: &mut State, tx| {
        if clears_origin {
            clear_origin(s);
        }
        navigate_in_host(s, &nav_host, &target, tx);
    })
}

fn view_notebooks_chip(
    s: &State,
    cx: &Cx<State>,
    source_id: &str,
    item_nbs: &[Notebook],
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let menu_key = format!("source-page/nbs/{source_id}");
    let open = s.ui.is_open(&menu_key);
    let count = item_nbs.len();
    let suffix = if count == 1 { "" } else { "s" };
    let chip_label = format!("in {count} notebook{suffix}");

    let trigger = button_with(
        cx,
        ButtonContent::Children(vec![
            text(&chip_label)
                .text_style(text_px(11.0, 14.0, weight::MEDIUM))
                .color(t.fg_secondary),
            icons::chevron_down(11.0, t.fg_tertiary),
        ]),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("{menu_key}/trigger"))
            .has_svg(true)
            .a11y_label(chip_label.clone()),
    );

    let entries: Vec<DropdownEntry> = item_nbs
        .iter()
        .map(|nb| {
            let nb_id = nb.doc.id.clone();
            let nb_name = if nb.doc.title.trim().is_empty() {
                "Untitled notebook".to_string()
            } else {
                nb.doc.title.clone()
            };
            let nav_host = host.clone();
            DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                nb_id.clone(),
                nb_name,
                DropdownMenuItemProps::default(),
                move |s, tx| {
                    navigate_in_host(s, &nav_host, &format!("/notebooks/{nb_id}"), tx);
                },
            ))
        })
        .collect();

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .align(Align::End)
            .min_width(180.0)
            .a11y_label("Notebooks containing this source"),
    )
}

fn view_tab_bar(
    s: &State,
    cx: &Cx<State>,
    source_id: &str,
    active: SourceTab,
    insights_count: usize,
    source: Option<&AgentSource>,
) -> El {
    let t = tok(cx);
    let tabs: [(SourceTab, String); 3] = [
        (SourceTab::Content, "Content".to_string()),
        (
            SourceTab::Insights,
            if insights_count > 0 {
                format!("Insights \u{00b7} {insights_count}")
            } else {
                "Insights".to_string()
            },
        ),
        (SourceTab::Details, "Details".to_string()),
    ];

    let mut bar = row()
        .key(format!("source-page/tabs/{source_id}"))
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(16.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    for (tab_kind, label) in tabs {
        let is_active = tab_kind == active;
        let id_owned = source_id.to_owned();
        let mut tab_btn = el()
            .key(format!("source-page/tab/{source_id}/{tab_kind:?}"))
            .h_full()
            .px(2.0)
            .center()
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .role("tab")
            .checked(is_active)
            .label(label.clone())
            .on_press(move |s: &mut State, _tx| {
                s.viewers
                    .sources
                    .active_tab
                    .insert(id_owned.clone(), tab_kind);
            })
            .child(
                text(&label)
                    .text_style(text_xs(if is_active {
                        weight::SEMIBOLD
                    } else {
                        weight::MEDIUM
                    }))
                    .color(if is_active {
                        t.fg_primary
                    } else {
                        t.fg_tertiary
                    }),
            );
        if is_active {
            tab_btn = tab_btn.border_sides([0.0, 0.0, 2.0, 0.0], t.fg_accent);
        }
        bar = bar.child(tab_btn);
    }

    bar = bar.child(spacer());

    // Compact metadata summary & Refresh button on the right of the tab bar.
    if let Some(src) = source {
        let now = now_ms();
        let meta = origin_line(src, now);
        let (word, tone) = status_word(src);
        let dot_color = status_dot_color(t, tone);
        let refreshing = s.viewers.sources.refresh_inflight.contains(source_id);

        if !meta.is_empty() {
            bar = bar.child(
                text(meta)
                    .text_style(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .truncate(),
            );
        }

        let mut dot = el().size(6.0, 6.0).radius(radius::FULL).fill(dot_color);
        if tone == crate::viewers::sources::origin::StatusTone::Run || refreshing {
            dot = dot.looping(LoopSpec::opacity(1.6, 0.0, 0.35, 1.0));
        }
        bar = bar.child(
            row()
                .items_center()
                .gap(5.0)
                .child(dot)
                .child(
                    text(word.replace(" \u{00b7} retry", ""))
                        .text_style(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );

        let ref_id = source_id.to_owned();
        let mut ref_icon = icons::refresh_cw(12.0, t.fg_secondary);
        if refreshing {
            ref_icon = ref_icon.looping(LoopSpec::rotation(1.0).essential(true));
        }
        let refresh_btn = button_with(
            cx,
            ButtonContent::Children(vec![
                ref_icon,
                text("Refresh now")
                    .text_style(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.fg_secondary),
            ]),
            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                .key(format!("source-page/quick-refresh/{source_id}"))
                .disabled(refreshing)
                .has_svg(true)
                .a11y_label("Refresh source now"),
        )
        .on_press(move |s: &mut State, _tx| {
            refresh_source(s, &ref_id);
        });
        bar = bar.child(refresh_btn);
    }

    bar
}

fn view_content_tab(
    s: &State,
    cx: &Cx<State>,
    source_id: &str,
    source: Option<&AgentSource>,
) -> El {
    let t = tok(cx);
    let md = s.viewers.sources.markdown_by_source.get(source_id);
    let md_loading = s.viewers.sources.markdown_loading.contains(source_id);
    let md_err = s.viewers.sources.markdown_errors.get(source_id);

    let mut inner = col()
        .w_full()
        .max_w(768.0)
        .min_w(0.0)
        .gap(14.0);

    // Media bar for audio / video / YouTube sources (`SourcePage.tsx:MediaBar`).
    if let Some(src) = source.filter(|src| is_media(src)) {
        let dur_label = src
            .duration_ms
            .map(fmt_mmss)
            .unwrap_or_else(|| "0:00".to_string());
        let media_bar = row()
            .key(format!("source-page/media-bar/{source_id}"))
            .w_full()
            .items_center()
            .gap(10.0)
            .px(12.0)
            .py(8.0)
            .radius(radius::SM)
            .fill(t.bg_layer_1)
            .border(1.0, t.border_subtle)
            .opacity(0.75)
            .help("Media playback scrubber (read-only transcript preview)")
            .child(
                el().grow(1.0)
                    .h(4.0)
                    .radius(radius::FULL)
                    .fill(t.border_default),
            )
            .child(
                text(format!("0:00 / {dur_label}"))
                    .text_style(text_xs_mono(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        inner = inner.child(media_bar);
    }

    if let Some(err) = md_err {
        let retry_id = source_id.to_owned();
        let retry_btn = button_with(
            cx,
            "Retry",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("source-page/md-retry/{source_id}")),
        )
        .on_press(move |s: &mut State, _tx| {
            fetch_source_markdown(s, &retry_id);
        });
        inner = inner.child(
            col()
                .w_full()
                .padding(14.0)
                .gap(8.0)
                .radius(radius::SM)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(
                    text(err)
                        .text_style(text_sm(weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                )
                .child(row().child(retry_btn)),
        );
    } else if md.is_none() && md_loading {
        for (i, w) in [(0, 260.0), (1, 520.0), (2, 420.0)] {
            inner = inner.child(
                el().key(format!("source-page/md-skel/{source_id}/{i}"))
                    .w(w)
                    .max_w(720.0)
                    .h(14.0)
                    .radius(4.0)
                    .fill(t.muted.alpha(0.4)),
            );
        }
    } else if let Some(md_str) = md {
        if md_str.trim().is_empty() {
            let empty_msg = match source.map(|src| src.status) {
                Some(SourceStatus::Running) => "Extracting content\u{2026}",
                Some(SourceStatus::Queued | SourceStatus::New) => {
                    "Queued for extraction\u{2026}"
                }
                Some(SourceStatus::Failed) => {
                    "Extraction failed. Open the Details tab or press Refresh now to retry."
                }
                _ => "No extracted text yet.",
            };
            inner = inner.child(
                text(empty_msg)
                    .text_style(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            );
        } else {
            let raw_ver = s
                .viewers
                .sources
                .markdown_versions
                .get(source_id)
                .copied()
                .unwrap_or(1);
            let memo_ver = (raw_ver << 1) | u64::from(cx.system_dark());
            let memo_id = format!("source-page/md-memo/{source_id}");
            let md_key = format!("source-page/md-el/{source_id}");
            let md_body = md_str.as_str();
            let rendered = rune::memo(memo_id, memo_ver, || {
                let kit = crate::theme_kit::kit(cx);
                el().w_full().min_w(0.0).child(
                    Markdown::new(md_body)
                        .key(md_key)
                        .selectable(true)
                        .build(&kit),
                )
            });
            inner = inner.child(rendered);
        }
    } else {
        inner = inner.child(
            text("Loading\u{2026}")
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    col()
        .key(format!("source-page/content-scroll/{source_id}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .px(24.0)
        .py(16.0)
        .child(inner)
}

fn view_insights_tab(
    s: &State,
    cx: &Cx<State>,
    source_id: &str,
    sections: &[InsightSection],
    return_nb: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let running = s.viewers.sources.insight_running.contains(source_id);
    let menu_key = format!("source-page/insight-run/{source_id}");
    let menu_open = s.ui.is_open(&menu_key);

    let mut trigger_children: Vec<El> = Vec::new();
    if running {
        trigger_children.push(
            icons::loader_2(13.0, t.fg_tertiary)
                .looping(LoopSpec::rotation(1.0).essential(true)),
        );
        trigger_children.push(
            text("Running\u{2026}")
                .text_style(text_xs(weight::MEDIUM))
                .color(t.fg_tertiary),
        );
    } else {
        trigger_children.push(
            text("Run")
                .text_style(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        );
    }
    trigger_children.push(icons::chevron_down(12.0, t.fg_tertiary));

    let run_trigger = button_with(
        cx,
        ButtonContent::Children(trigger_children),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("{menu_key}/trigger"))
            .disabled(running)
            .has_svg(true)
            .a11y_label("Run insight"),
    );

    let skill_names: Vec<String> = match &s.viewers.sources.insight_skills {
        Some(list) if !list.is_empty() => list.clone(),
        _ => BUILTINS.iter().map(|&(k, _)| k.to_string()).collect(),
    };
    let builtins: Vec<String> = skill_names
        .iter()
        .filter(|n| builtin_label(n).is_some())
        .cloned()
        .collect();
    let custom: Vec<String> = skill_names
        .iter()
        .filter(|n| builtin_label(n).is_none())
        .cloned()
        .collect();

    let mut entries: Vec<DropdownEntry> = Vec::new();
    if let Some(err) = &s.viewers.sources.insight_skills_error {
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            "skills-err",
            err.clone(),
            DropdownMenuItemProps::default().disabled(true),
            |_, _| {},
        )));
    }
    for name in builtins {
        let label = builtin_label(&name).unwrap_or(&name).to_string();
        let id_run = source_id.to_owned();
        let name_run = name.clone();
        entries.push(DropdownEntry::Item(dropdown_menu_item(
            cx,
            &menu_key,
            name,
            label,
            DropdownMenuItemProps::default(),
            move |s, _tx| {
                run_insight(s, &id_run, &name_run, true);
            },
        )));
    }
    if !custom.is_empty() {
        entries.push(DropdownEntry::Separator);
        entries.push(DropdownEntry::Label("Skills".to_string(), false));
        for skill in custom {
            let id_run = source_id.to_owned();
            let skill_run = skill.clone();
            entries.push(DropdownEntry::Item(dropdown_menu_item(
                cx,
                &menu_key,
                skill.clone(),
                skill,
                DropdownMenuItemProps::default(),
                move |s, _tx| {
                    run_insight(s, &id_run, &skill_run, false);
                },
            )));
        }
    }

    let run_menu = dropdown_menu_with(
        cx,
        menu_key,
        menu_open,
        run_trigger,
        entries,
        DropdownMenuProps::default()
            .align(Align::End)
            .min_width(180.0)
            .a11y_label("Run insight menu"),
    );

    let top_row = row()
        .w_full()
        .items_center()
        .gap(8.0)
        .child(
            text(format!("Insights \u{00b7} {}", sections.len()))
                .text_style(text_xs(weight::SEMIBOLD))
                .color(t.fg_secondary),
        )
        .child(spacer())
        .child(run_menu);

    let mut inner = col()
        .w_full()
        .max_w(768.0)
        .min_w(0.0)
        .gap(12.0)
        .child(top_row);

    if sections.is_empty() {
        inner = inner.child(
            el().w_full()
                .padding(16.0)
                .radius(radius::SM)
                .border(1.0, t.border_subtle)
                .border_dash(4.0, 3.0)
                .child(
                    text("No insights yet \u{2014} Run \u{25be} generates one.")
                        .text_style(text_sm(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap(),
                ),
        );
    } else {
        for (idx, sec) in sections.iter().enumerate() {
            let prom_key = format!("{source_id}/{}", sec.id);
            let promoting = s.viewers.sources.insight_promoting.contains(&prom_key);
            let src_id = source_id.to_owned();
            let blk_id = sec.id.clone();
            let nb_opt = return_nb.map(str::to_owned);
            let nav_host = host.clone();

            let promote_btn = button_with(
                cx,
                if promoting {
                    "Promoting\u{2026}"
                } else {
                    "Promote to note"
                },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("source-page/promote/{source_id}/{idx}"))
                    .disabled(promoting),
            )
            .on_press(move |s: &mut State, _tx| {
                promote_insight(s, &src_id, &blk_id, nb_opt.clone(), nav_host.clone());
            });

            let mut meta_parts: Vec<&str> = Vec::new();
            if let Some(m) = &sec.model {
                meta_parts.push(m.as_str());
            }
            if let Some(d) = &sec.date {
                meta_parts.push(d.as_str());
            }

            let mut head_left = col().grow(1.0).min_w(0.0).gap(2.0).child(
                text(&sec.name)
                    .text_style(text_sm(weight::SEMIBOLD))
                    .color(t.fg_primary)
                    .wrap(),
            );
            if !meta_parts.is_empty() {
                head_left = head_left.child(
                    text(meta_parts.join(" \u{00b7} "))
                        .text_style(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }

            let mut card = col()
                .key(format!("source-page/insight-sec/{source_id}/{idx}"))
                .w_full()
                .min_w(0.0)
                .padding(14.0)
                .gap(8.0)
                .radius(radius::SM)
                .fill(t.background)
                .border(1.0, t.border_subtle)
                .child(
                    row()
                        .w_full()
                        .items_start()
                        .justify_between()
                        .gap(8.0)
                        .child(head_left)
                        .child(promote_btn),
                );

            let mut num_ordinal = 0usize;
            for (bi, blk) in sec.blocks.iter().enumerate() {
                let blk_el = match blk {
                    InsightBlock::Paragraph(p) => {
                        num_ordinal = 0;
                        text(p)
                            .key(format!("source-page/ins-b/{source_id}/{idx}/{bi}"))
                            .text_style(text_sm(weight::NORMAL))
                            .color(t.fg_primary)
                            .wrap()
                            .selectable(true)
                    }
                    InsightBlock::Bullet(b) => {
                        num_ordinal = 0;
                        row()
                            .key(format!("source-page/ins-b/{source_id}/{idx}/{bi}"))
                            .w_full()
                            .min_w(0.0)
                            .items_start()
                            .gap(6.0)
                            .pl(4.0)
                            .child(
                                text("\u{2022}")
                                    .text_style(text_sm(weight::NORMAL))
                                    .color(t.fg_tertiary),
                            )
                            .child(
                                text(b)
                                    .text_style(text_sm(weight::NORMAL))
                                    .color(t.fg_primary)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .wrap()
                                    .selectable(true),
                            )
                    }
                    InsightBlock::Numbered(n) => {
                        num_ordinal += 1;
                        row()
                            .key(format!("source-page/ins-b/{source_id}/{idx}/{bi}"))
                            .w_full()
                            .min_w(0.0)
                            .items_start()
                            .gap(6.0)
                            .pl(4.0)
                            .child(
                                text(format!("{num_ordinal}."))
                                    .text_style(text_sm(weight::NORMAL))
                                    .color(t.fg_tertiary),
                            )
                            .child(
                                text(n)
                                    .text_style(text_sm(weight::NORMAL))
                                    .color(t.fg_primary)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .wrap()
                                    .selectable(true),
                            )
                    }
                    InsightBlock::Heading(h) => {
                        num_ordinal = 0;
                        text(h)
                            .key(format!("source-page/ins-b/{source_id}/{idx}/{bi}"))
                            .text_style(text_xs(weight::SEMIBOLD))
                            .color(t.fg_secondary)
                            .wrap()
                            .selectable(true)
                    }
                };
                card = card.child(blk_el);
            }
            inner = inner.child(card);
        }
    }

    col()
        .key(format!("source-page/insights-scroll/{source_id}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .px(24.0)
        .py(16.0)
        .child(inner)
}

#[allow(clippy::too_many_arguments)]
fn view_details_tab(
    s: &State,
    cx: &Cx<State>,
    source_id: &str,
    source: Option<&AgentSource>,
    source_err: Option<&String>,
    item_nbs: &[Notebook],
    _return_nb: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);

    let Some(src) = source else {
        let msg = source_err
            .map(String::as_str)
            .unwrap_or("Loading\u{2026}");
        return col()
            .key(format!("source-page/details-loading/{source_id}"))
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .padding(24.0)
            .child(
                text(msg)
                    .text_style(text_sm(weight::NORMAL))
                    .color(if source_err.is_some() {
                        t.status_danger_fg
                    } else {
                        t.fg_tertiary
                    })
                    .wrap(),
            );
    };

    let now = now_ms();
    let (status_raw, _) = status_word(src);
    let status_clean = status_raw.replace(" \u{00b7} retry", "");
    let attempts_str = if src.attempts == 1 {
        "1 attempt".to_string()
    } else {
        format!("{} attempts", src.attempts)
    };
    let origin_value = format!(
        "{} \u{00b7} {}",
        origin_label(&src.origin),
        origin_detail(&src.origin)
    );
    let fetched_value = src
        .fetched_ms
        .map(|ms| format_at_ms(ms.max(0) as u64, now))
        .unwrap_or_else(|| "\u{2014}".to_string());
    let sha_value = src
        .content_sha
        .as_deref()
        .map(|sha| sha.chars().take(12).collect::<String>())
        .unwrap_or_else(|| "\u{2014}".to_string());

    let mut size_parts: Vec<String> = Vec::new();
    if let Some(b) = src.bytes {
        size_parts.push(fmt_bytes(b));
    }
    if let Some(w) = src.words {
        size_parts.push(format!("{} words", fmt_int(w)));
    }
    if let Some(p) = src.pages {
        size_parts.push(format!("{p} pages"));
    }
    if let Some(d) = src.duration_ms {
        size_parts.push(fmt_mmss(d));
    }
    let size_value = if size_parts.is_empty() {
        "\u{2014}".to_string()
    } else {
        size_parts.join(" \u{00b7} ")
    };

    let mut status_cell = col().grow(1.0).min_w(0.0).gap(2.0).child(
        text(format!("{status_clean} \u{00b7} {attempts_str}"))
            .text_style(text_sm(weight::NORMAL))
            .color(t.fg_primary)
            .wrap(),
    );
    if let Some(err) = src.error.as_deref().filter(|e| !e.trim().is_empty()) {
        status_cell = status_cell.child(
            text(err)
                .text_style(text_xs(weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap()
                .selectable(true),
        );
    }

    let mut table = col()
        .w_full()
        .min_w(0.0)
        .radius(radius::SM)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .child(kv_row(
            t,
            "origin",
            text(origin_value)
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_primary)
                .wrap()
                .selectable(true),
            true,
        ))
        .child(kv_row(t, "status", status_cell, true))
        .child(kv_row(
            t,
            "fetched",
            text(fetched_value)
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_primary),
            true,
        ))
        .child(kv_row(
            t,
            "content sha",
            text(sha_value)
                .text_style(text_xs_mono(weight::NORMAL))
                .color(t.fg_secondary)
                .selectable(true),
            true,
        ));

    if let Some(cs) = src.changed_since {
        table = table.child(kv_row(
            t,
            "changed since",
            text(format_at_ms(cs.max(0) as u64, now))
                .text_style(text_sm(weight::NORMAL))
                .color(t.status_warning_fg),
            true,
        ));
    }

    table = table.child(kv_row(
        t,
        "size",
        text(size_value)
            .text_style(text_sm(weight::NORMAL))
            .color(t.fg_primary),
        false,
    ));

    // ---- Action buttons: Re-fetch | Open original | Delete ----
    let refreshing = s.viewers.sources.refresh_inflight.contains(source_id);
    let ref_id = source_id.to_owned();
    let mut ref_icon = icons::refresh_cw(13.0, t.fg_primary);
    if refreshing {
        ref_icon = ref_icon.looping(LoopSpec::rotation(1.0).essential(true));
    }
    let refetch_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            ref_icon,
            text("Re-fetch")
                .text_style(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        ]),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("source-page/refetch/{source_id}"))
            .disabled(refreshing)
            .has_svg(true),
    )
    .on_press(move |s: &mut State, _tx| {
        refresh_source(s, &ref_id);
    });

    let openable = origin_openable_url(&src.origin).map(str::to_owned);
    let open_enabled = openable.is_some();
    let mut open_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::external_link(13.0, t.fg_primary),
            text("Open original")
                .text_style(text_xs(weight::MEDIUM))
                .color(t.fg_primary),
        ]),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("source-page/open-orig/{source_id}"))
            .disabled(!open_enabled)
            .has_svg(true),
    );
    if let Some(url) = openable {
        open_btn = open_btn.on_press(move |_s: &mut State, tx| {
            let _ = tx.open_url(&url);
        });
    } else {
        open_btn = open_btn.help("hub-local");
    }

    let del_id = source_id.to_owned();
    let delete_btn = button_with(
        cx,
        ButtonContent::Children(vec![
            icons::trash_2(13.0, t.status_danger_fg),
            text("Delete")
                .text_style(text_xs(weight::MEDIUM))
                .color(t.status_danger_fg),
        ]),
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key(format!("source-page/delete-open/{source_id}"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, _tx| {
        s.viewers.sources.delete_confirm_source = Some(del_id.clone());
    });

    let actions_row = row()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(8.0)
        .child(refetch_btn)
        .child(open_btn)
        .child(spacer())
        .child(delete_btn);

    // ---- "In notebooks" membership list ----
    let nbs_loading = s.viewers.sources.item_notebooks_loading.contains(source_id);
    let mut nbs_section = col().w_full().min_w(0.0).gap(8.0).child(
        text("In notebooks")
            .text_style(text_xs(weight::SEMIBOLD))
            .color(t.fg_secondary),
    );

    if nbs_loading && item_nbs.is_empty() {
        nbs_section = nbs_section.child(
            text("Loading\u{2026}")
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    } else if item_nbs.is_empty() {
        nbs_section = nbs_section.child(
            text("None.")
                .text_style(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    } else {
        for nb in item_nbs {
            let nb_id = nb.doc.id.clone();
            let nb_name = if nb.doc.title.trim().is_empty() {
                "Untitled notebook".to_string()
            } else {
                nb.doc.title.clone()
            };
            let nav_id = nb_id.clone();
            let nav_host = host.clone();
            let rm_nb = nb_id.clone();
            let rm_src = source_id.to_owned();

            let nb_link = el()
                .key(format!("source-page/nb-link/{source_id}/{nb_id}"))
                .grow(1.0)
                .min_w(0.0)
                .radius(4.0)
                .px(4.0)
                .py(2.0)
                .hover_fill(t.bg_layer_1)
                .cursor(Cursor::Pointer)
                .focusable(true)
                .press_on_return()
                .role("link")
                .on_press(move |s: &mut State, tx| {
                    navigate_in_host(s, &nav_host, &format!("/notebooks/{nav_id}"), tx);
                })
                .child(
                    text(&nb_name)
                        .text_style(text_sm(weight::MEDIUM))
                        .color(t.fg_primary)
                        .truncate(),
                );

            let rm_btn = button_with(
                cx,
                "Remove",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("source-page/nb-rm/{source_id}/{nb_id}")),
            )
            .on_press(move |s: &mut State, _tx| {
                remove_from_notebook(s, &rm_nb, &rm_src);
            });

            nbs_section = nbs_section.child(
                row()
                    .key(format!("source-page/nb-row/{source_id}/{nb_id}"))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .justify_between()
                    .gap(8.0)
                    .px(10.0)
                    .py(6.0)
                    .radius(radius::SM)
                    .fill(t.background)
                    .border(1.0, t.border_subtle)
                    .child(nb_link)
                    .child(rm_btn),
            );
        }
    }

    let inner = col()
        .w_full()
        .max_w(768.0)
        .min_w(0.0)
        .gap(16.0)
        .child(table)
        .child(actions_row)
        .child(nbs_section);

    col()
        .key(format!("source-page/details-scroll/{source_id}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .items_center()
        .px(24.0)
        .py(16.0)
        .child(inner)
}

fn kv_row(t: &crate::theme::Tok, label: &str, value: El, divider: bool) -> El {
    let mut r = row()
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(12.0)
        .px(12.0)
        .py(9.0)
        .child(
            el().w(116.0).child(
                text(label)
                    .text_style(text_xs(weight::MEDIUM))
                    .color(t.fg_tertiary),
            ),
        )
        .child(el().grow(1.0).min_w(0.0).child(value));
    if divider {
        r = r.border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);
    }
    r
}

fn view_delete_dialog(
    s: &State,
    cx: &Cx<State>,
    source_id: &str,
    source: Option<&AgentSource>,
    item_nbs: &[Notebook],
    return_nb: Option<&str>,
    host: &ViewHost,
) -> El {
    let open = s.viewers.sources.delete_confirm_source.as_deref() == Some(source_id);
    if !open {
        return el()
            .key(format!("source-page/del-dlg-none/{source_id}"))
            .size(0.0, 0.0);
    }
    let title = source
        .map(source_title)
        .unwrap_or_else(|| "this source".to_string());
    let other_count = match return_nb {
        Some(nb) => item_nbs.iter().filter(|n| n.doc.id != nb).count(),
        None => item_nbs.len(),
    };
    let mut desc = "The source and its text are removed for good.".to_string();
    if other_count > 0 {
        let sfx = if other_count == 1 { "" } else { "s" };
        desc.push_str(&format!(" Also in {other_count} other notebook{sfx}."));
    }

    let cancel_btn = button_with(
        cx,
        "Cancel",
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("source-page/del-cancel")
            .disabled(s.viewers.sources.deleting),
    )
    .on_press(|s: &mut State, _tx| {
        s.viewers.sources.delete_confirm_source = None;
    });

    let del_id = source_id.to_owned();
    let del_nb = return_nb.map(str::to_owned);
    let del_host = host.clone();
    let confirm_btn = button_with(
        cx,
        if s.viewers.sources.deleting {
            "Deleting\u{2026}"
        } else {
            "Delete"
        },
        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Sm)
            .key("source-page/del-confirm")
            .disabled(s.viewers.sources.deleting),
    )
    .on_press(move |s: &mut State, _tx| {
        delete_source(s, &del_id, del_nb.clone(), del_host.clone());
    });

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(
                cx,
                Some("source-page/del-title"),
                format!("Delete \u{201c}{title}\u{201d}?"),
            ),
            dialog_description(cx, Some("source-page/del-desc"), desc),
        ]))
        .child(dialog_footer(
            cx,
            vec![cancel_btn, confirm_btn],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        format!("source-page/del-dlg/{source_id}"),
        true,
        content,
        DialogProps::default()
            .max_width(440.0)
            .title_key("source-page/del-title")
            .description_key("source-page/del-desc")
            .on_close(|s, _tx| {
                if !s.viewers.sources.deleting {
                    s.viewers.sources.delete_confirm_source = None;
                }
            }),
    )
}
