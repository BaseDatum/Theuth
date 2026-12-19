//! Knowledge document viewer (`Document.tsx`): top `SectionRow` breadcrumb & actions,
//! `.theuth-paper` Markdown reader with clickable `[[wiki]]` and relative links, YAML frontmatter
//! badges, right-hand `Backlinks`/`Links` rail, raw Markdown `CodeEditor` sheet (`720 px`),
//! read-only historical snapshot viewer, and Delete confirmation AlertDialog.
//!
//! Owned by lane `viewer-knowledge`.

use std::collections::HashMap;
use std::rc::Rc;

use rune::{
    Align, Cx, El, LinkPaint, ScrollSpec, Span, Tx, col, el, row, text,
};
use rune_kit::{Markdown, TextLink};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::harness_glyph::theta_glyph;
use crate::status::NoticeKind;
use crate::theme::{
    Tok, text_base, text_px, text_sm, text_sm_mono, text_xs, text_xs_mono, tok, weight,
};
use crate::theme_kit::kit;
use crate::ui::badge::{BadgeVariant, badge};
use crate::ui::button::{ButtonContent, ButtonProps, ButtonSize, ButtonVariant, button, button_with};
use crate::ui::dialog::{
    DialogFooterProps, DialogProps, dialog_description, dialog_footer, dialog_header, dialog_title,
    dialog_with,
};
use crate::ui::sheet::{
    SheetProps, SheetSide, sheet_description, sheet_header, sheet_title, sheet_with,
};
use crate::ui::tooltip::tooltip;
use crate::wire::types::{Concept, RpcComposeSource};

use super::frontmatter::{is_reserved_id, strip_frontmatter};
use super::status::status_badge;
use super::{
    LinkKind, ask_theuth_about, attach_to_chat, backlinks, classify_link, clear_selection,
    delete_active_doc, editor, frontmatter, open_doc, open_historical_snapshot, open_history_sheet,
    open_new_dialog, open_raw_editor, push_toast, request_leave_editor, resolve_link,
};

/// Prefix applied to synthetic `[[wiki]]` link targets so `link_style`, `link_help`, and
/// `on_link_tx` distinguish wiki-links cleanly from URLs while resolving through `resolve_link`.
const WIKI_PREFIX: &str = "wiki:";

/// Renders the right-hand document pane for the active concept, draft, or historical snapshot.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
    let k = &s.viewers.knowledge;

    let id = k
        .draft_mode
        .as_ref()
        .map(|(id, _)| id.as_str())
        .or_else(|| k.historical_mode.as_ref().map(|(id, _, _)| id.as_str()))
        .or_else(|| k.current_doc.as_ref().map(|c| c.meta.id.as_str()))
        .or(k.selected_path.as_deref())
        .unwrap_or("");

    // 1. Draft creation mode (`?draft=<title>` in `Document.tsx:140-159`).
    if k.draft_mode.is_some() {
        let body = editor::view(s, cx);
        return frame(s, cx, id, Vec::new(), body);
    }

    // 2. Read-only historical snapshot mode (`?change=...&snapshot=...` in `Document.tsx:160-170`).
    if let Some((hist_id, change, snapshot)) = &k.historical_mode {
        let hist_id_c = hist_id.clone();
        let change_c = change.clone();
        let changes_action = action_btn(
            cx,
            "knowledge/doc/action-changes",
            "Changes",
            icons::history(16.0, t.fg_secondary),
            false,
            false,
            Rc::new(move |st: &mut State, _tx: &mut Tx| {
                open_history_sheet(st, Some(hist_id_c.clone()), Some(change_c.clone()));
            }),
        );
        let body = historical_view(s, cx, hist_id, change, snapshot);
        return frame(s, cx, hist_id, vec![changes_action], body);
    }

    // 3. Loading state (`Document.tsx:171-182`).
    if k.doc_loading && k.current_doc.is_none() {
        let skel = col()
            .key("knowledge/doc/loading")
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .items_center()
            .padding(24.0)
            .child(
                col()
                    .w_full()
                    .max_w(768.0)
                    .gap(12.0)
                    .child(skeleton_bar(t, 32.0, 0.5))
                    .child(skeleton_bar(t, 16.0, 0.75))
                    .child(skeleton_bar(t, 16.0, 0.66)),
            );
        return frame(s, cx, id, Vec::new(), skel);
    }

    // 4. Error / Not found state (`Document.tsx:183-204`).
    if let Some(err) = &k.doc_error
        && k.current_doc.is_none()
    {
        let id_create = id.to_owned();
        let id_hist = id.to_owned();
        let err_body = col()
            .key("knowledge/doc/error")
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .min_h(0.0)
            .items_center()
            .justify_center()
            .px(24.0)
            .gap(8.0)
            .child(
                text(err.clone())
                    .font(text_sm(weight::NORMAL))
                    .color(t.danger)
                    .align(Align::Center)
                    .wrap(),
            )
            .child(
                row()
                    .flex_wrap()
                    .justify_center()
                    .gap(4.0)
                    .child(
                        button(cx, format!("Create {id}"), ButtonVariant::Ghost, ButtonSize::Sm)
                            .key("knowledge/doc/error/create")
                            .on_press(move |st: &mut State, tx: &mut Tx| {
                                open_new_dialog(st, &id_create, &id_create, tx);
                            }),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::El(
                                row()
                                    .items_center()
                                    .gap(6.0)
                                    .child(icons::history(14.0, t.foreground))
                                    .child(
                                        text("History")
                                            .font(text_sm(weight::MEDIUM))
                                            .color(t.foreground),
                                    ),
                            ),
                            ButtonProps::default()
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .key("knowledge/doc/error/history"),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            open_history_sheet(st, Some(id_hist.clone()), None);
                        }),
                    ),
            );
        return frame(s, cx, id, Vec::new(), err_body);
    }

    // 5. Loaded concept (`Document.tsx:205-274`).
    let Some(concept) = &k.current_doc else {
        let empty = col()
            .key("knowledge/doc/empty")
            .w_full()
            .grow(1.0)
            .items_center()
            .justify_center()
            .child(
                text("Select a document")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        return frame(s, cx, id, Vec::new(), empty);
    };

    let rail_visible = k.rail_open && k.backlinks_open;
    let actions = document_actions(cx, concept, rail_visible);

    let mut content_row = row()
        .key(format!("knowledge/doc/split/{}", concept.meta.id))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .child(paper_reader(s, cx, concept));

    if rail_visible
        && let Some(rail) = backlinks::view(s, cx)
    {
        content_row = content_row.child(rail);
    }

    let mut out = frame(s, cx, &concept.meta.id, actions, content_row);

    // "Open raw" slide-over CodeEditor sheet (`Document.tsx:241-268`, width 720 px).
    if k.editing {
        let raw_header = sheet_header(vec![
            sheet_title(cx, Some("knowledge/raw-sheet/title"), &concept.meta.id),
            sheet_description(
                cx,
                Some("knowledge/raw-sheet/desc"),
                "Raw markdown and header; ⌘S writes the file.",
            ),
        ])
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

        let raw_panel = col()
            .key("knowledge/raw-sheet/panel")
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .child(raw_header)
            .child(editor::view(s, cx));

        out = out.child(sheet_with(
            cx,
            "knowledge/raw-sheet",
            true,
            raw_panel,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(720.0)
                .gap(0.0)
                .close_on_outside_click(true)
                .title_key("knowledge/raw-sheet/title")
                .description_key("knowledge/raw-sheet/desc")
                .on_close(|st: &mut State, tx: &mut Tx| {
                    request_leave_editor(st, tx);
                }),
        ));
    }

    // Delete confirmation AlertDialog (`Document.tsx:423-445`).
    if k.delete_confirm_open {
        out = out.child(delete_dialog(cx, concept, k.deleting));
    }

    out
}

/// Top `SectionRow` (`h: 44 px`, bottom `border_subtle`) + body column (`DocumentPage.tsx` `Frame`).
fn frame(
    s: &State,
    cx: &mut Cx<State>,
    id: &str,
    actions: Vec<El>,
    body: El,
) -> El {
    let t = tok(cx);
    let narrow = cx.window_width() < 768.0;

    let mut bar = row()
        .key("knowledge/doc/bar")
        .w_full()
        .h(44.0)
        .shrink_by(0.0)
        .px(16.0)
        .gap(8.0)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle);

    if narrow {
        let host = s.viewers.knowledge.active_host.clone();
        bar = bar.child(
            button_with(
                cx,
                ButtonContent::El(icons::arrow_left(16.0, t.fg_secondary)),
                ButtonProps::default()
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .key("knowledge/doc/back")
                    .a11y_label("Back to knowledge"),
            )
            .on_press(move |st: &mut State, tx: &mut Tx| {
                clear_selection(st, &host, tx);
            }),
        );
    }

    bar = bar.child(
        text(id)
            .font(text_xs_mono(weight::NORMAL))
            .color(t.fg_tertiary)
            .truncate()
            .min_w(0.0)
            .grow(1.0),
    );

    if !actions.is_empty() {
        let mut act_row = row().items_center().gap(2.0).shrink_by(0.0);
        for a in actions {
            act_row = act_row.child(a);
        }
        bar = bar.child(act_row);
    }

    col()
        .key(format!("knowledge/doc/frame/{id}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .child(bar)
        .child(body)
}

/// Top-right toolbar actions matching `Document.tsx:364-448`.
fn document_actions(cx: &mut Cx<State>, concept: &Concept, rail_open: bool) -> Vec<El> {
    let t = tok(cx);
    let meta_ask = concept.meta.clone();
    let meta_attach = concept.meta.clone();
    let raw_text = concept.text.clone();
    let id_hist = concept.meta.id.clone();
    let id_copy = concept.meta.id.clone();

    vec![
        action_btn(
            cx,
            "knowledge/doc/action-ask",
            "Ask theuth…",
            theta_glyph(16.0, t.fg_secondary),
            false,
            false,
            Rc::new(move |st: &mut State, tx: &mut Tx| {
                ask_theuth_about(st, &meta_ask, tx);
            }),
        ),
        action_btn(
            cx,
            "knowledge/doc/action-attach",
            "Attach to chat…",
            icons::message_square_plus(16.0, t.fg_secondary),
            false,
            false,
            Rc::new(move |st: &mut State, _tx: &mut Tx| {
                attach_to_chat(st, &meta_attach);
            }),
        ),
        action_btn(
            cx,
            "knowledge/doc/action-undo-agent",
            "Undo last agent edit",
            icons::undo_2(16.0, t.fg_tertiary),
            true,
            false,
            Rc::new(|_st: &mut State, _tx: &mut Tx| {}),
        ),
        action_btn(
            cx,
            "knowledge/doc/action-raw",
            "Open raw",
            icons::file_code(16.0, t.fg_secondary),
            false,
            false,
            Rc::new(move |st: &mut State, tx: &mut Tx| {
                open_raw_editor(st, &raw_text, tx);
            }),
        ),
        action_btn(
            cx,
            "knowledge/doc/action-history",
            "History",
            icons::history(16.0, t.fg_secondary),
            false,
            false,
            Rc::new(move |st: &mut State, _tx: &mut Tx| {
                open_history_sheet(st, Some(id_hist.clone()), None);
            }),
        ),
        action_btn(
            cx,
            "knowledge/doc/action-copy-id",
            "Copy id",
            icons::copy(16.0, t.fg_secondary),
            false,
            false,
            Rc::new(move |st: &mut State, tx: &mut Tx| {
                tx.copy(id_copy.clone());
                push_toast(st, NoticeKind::Done, "Copied");
            }),
        ),
        action_btn(
            cx,
            "knowledge/doc/action-delete",
            "Delete",
            icons::trash_2(16.0, t.fg_secondary),
            false,
            false,
            Rc::new(|st: &mut State, _tx: &mut Tx| {
                st.viewers.knowledge.delete_confirm_open = true;
            }),
        ),
        action_btn(
            cx,
            "knowledge/doc/action-rail",
            if rail_open { "Hide links" } else { "Show links" },
            icons::panel_right(16.0, if rail_open { t.foreground } else { t.fg_secondary }),
            false,
            rail_open,
            Rc::new(|st: &mut State, _tx: &mut Tx| {
                let next = !(st.viewers.knowledge.rail_open && st.viewers.knowledge.backlinks_open);
                st.viewers.knowledge.rail_open = next;
                st.viewers.knowledge.backlinks_open = next;
            }),
        ),
    ]
}

fn action_btn(
    cx: &mut Cx<State>,
    key: &str,
    label: &str,
    icon_el: El,
    disabled: bool,
    pressed: bool,
    on_press: Rc<dyn Fn(&mut State, &mut Tx)>,
) -> El {
    let t = tok(cx);
    let mut btn = button_with(
        cx,
        ButtonContent::El(icon_el),
        ButtonProps::default()
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .disabled(disabled)
            .key(key)
            .a11y_label(label),
    )
    .on_press(move |st: &mut State, tx: &mut Tx| {
        if !disabled {
            on_press(st, tx);
        }
    });

    if pressed {
        btn = btn.fill(t.layer_3);
    }

    tooltip(btn, label)
}

/// `.theuth-paper` card on `t.background` reading canvas (`ReadOnlyDocument` in `Document.tsx:284-362`).
fn paper_reader(s: &State, cx: &mut Cx<State>, concept: &Concept) -> El {
    let t = tok(cx);
    let meta = &concept.meta;
    let doc_id = meta.id.clone();
    let pad = if cx.window_width() >= 768.0 { 24.0 } else { 12.0 };

    // Paper header: 24px title + type/status/tag badges + description + facts + YAML extras.
    let title_el = text(if meta.title.is_empty() {
        meta.id.as_str()
    } else {
        meta.title.as_str()
    })
    .w_full()
    .min_w(0.0)
    .font(text_px(24.0, 32.0, weight::SEMIBOLD))
    .color(t.foreground)
    .wrap();

    let stripped = strip_frontmatter(&concept.text);
    let parsed_fm = stripped
        .frontmatter
        .map(frontmatter::parse_yaml);

    let mut badges_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .items_center()
        .gap(6.0);
    let mut has_badges = false;
    if !meta.r#type.is_empty() {
        badges_row = badges_row.child(badge(cx, meta.r#type.as_str(), BadgeVariant::Outline));
        has_badges = true;
    }
    if let Some(sb) = status_badge(cx, meta) {
        badges_row = badges_row.child(sb);
        has_badges = true;
    }
    if let Some(vis) = parsed_fm
        .as_ref()
        .and_then(|fm| fm.visibility.as_deref())
        .filter(|v| !v.is_empty() && *v != "shared")
    {
        badges_row = badges_row.child(badge(cx, vis, BadgeVariant::Secondary));
        has_badges = true;
    }
    for tag in &meta.tags {
        badges_row = badges_row.child(badge(cx, tag.as_str(), BadgeVariant::Secondary));
        has_badges = true;
    }

    let mut header = col()
        .key(format!("knowledge/doc/header/{doc_id}"))
        .w_full()
        .min_w(0.0)
        .pb(16.0)
        .mb(24.0)
        .gap(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(title_el);
    if has_badges {
        header = header.child(badges_row);
    }

    if !meta.description.trim().is_empty() {
        header = header.child(
            text(meta.description.clone())
                .font(text_base(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        );
    }

    let mut facts: Vec<&str> = Vec::new();
    if let Some(sc) = meta.scope.as_deref().filter(|v| !v.is_empty()) {
        facts.push(sc);
    }
    if let Some(src) = meta.source {
        facts.push(match src {
            RpcComposeSource::Harvest => "harvest",
            RpcComposeSource::Model => "model",
            RpcComposeSource::User => "user",
            RpcComposeSource::Sync => "sync",
            RpcComposeSource::Dreaming => "dreaming",
        });
    }
    if let Some(ts) = meta.timestamp.as_deref().filter(|v| !v.is_empty()) {
        facts.push(ts);
    }
    if !facts.is_empty() {
        header = header.child(
            text(facts.join(" · "))
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary)
                .wrap(),
        );
    }

    if let Some(ref fm) = parsed_fm {
        let mut rel_notes: Vec<El> = Vec::new();
        if let Some(ref sup) = fm.superseded_by {
            rel_notes.push(
                row()
                    .items_center()
                    .gap(4.0)
                    .child(
                        text("superseded by")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
                    .child(
                        text(sup.as_str())
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );
        }
        if let Some(ref merged) = fm.merged_into {
            rel_notes.push(
                row()
                    .items_center()
                    .gap(4.0)
                    .child(
                        text("merged into")
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary),
                    )
                    .child(
                        text(merged.as_str())
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.fg_secondary),
                    ),
            );
        }
        if !rel_notes.is_empty() {
            let mut r = row()
                .key(format!("knowledge/doc/fm-rel/{doc_id}"))
                .w_full()
                .min_w(0.0)
                .flex_wrap()
                .items_center()
                .gap(12.0);
            for n in rel_notes {
                r = r.child(n);
            }
            header = header.child(r);
        }
    }

    // Markdown body with `[[wiki]]` links and okf link semantics (external, internal, missing, reserved).
    let body = stripped.body;
    let exists_map: Rc<HashMap<String, bool>> = Rc::new(concept.links.iter().cloned().collect());
    let link_cache_key = (
        doc_id.clone(),
        concept.links.len(),
        concept.links.iter().filter(|(_, ok)| *ok).count(),
        cx.system_dark(),
    );

    let id_style = doc_id.clone();
    let exists_style = exists_map.clone();
    let c_tertiary = t.fg_tertiary;
    let c_danger = t.danger;

    let id_help = doc_id.clone();
    let exists_help = exists_map.clone();

    let id_click = doc_id.clone();
    let exists_click = exists_map;

    let md = Markdown::new(body)
        .key(format!("knowledge/doc/md/{doc_id}"))
        .selectable(true)
        .scroll_wide(true)
        .wrap_anywhere(true)
        .text_links("knowledge-wiki-links", extract_wiki_links)
        .link_style(move |href: &str| {
            let raw = href.strip_prefix(WIKI_PREFIX).unwrap_or(href);
            let kind = classify_link(raw);
            if !matches!(kind, LinkKind::Absolute | LinkKind::Relative) {
                return None;
            }
            let target = resolve_link(&id_style, raw);
            let inert = target.as_deref().is_none_or(is_reserved_id);
            if inert {
                return Some((
                    Span::new(0, 0).color(c_tertiary),
                    LinkPaint::new().color(c_tertiary),
                ));
            }
            let missing = target
                .as_deref()
                .is_some_and(|tgt| exists_style.get(tgt) == Some(&false));
            if missing {
                return Some((
                    Span::new(0, 0).color(c_danger).underline(c_danger),
                    LinkPaint::new().color(c_danger).underline(c_danger),
                ));
            }
            None
        })
        .link_help_key(link_cache_key.clone())
        .link_help(move |href: &str| {
            let raw = href.strip_prefix(WIKI_PREFIX).unwrap_or(href);
            let kind = classify_link(raw);
            if !matches!(kind, LinkKind::Absolute | LinkKind::Relative) {
                return None;
            }
            let target = resolve_link(&id_help, raw);
            if target.as_deref().is_none_or(is_reserved_id) {
                return Some("Not a document".to_owned());
            }
            let tgt = target?;
            if exists_help.get(&tgt) == Some(&false) {
                Some("Missing: click to create".to_owned())
            } else {
                Some(tgt)
            }
        })
        .on_link_key(link_cache_key)
        .on_link_tx::<State>(move |st: &mut State, href: &str, tx: &mut Tx| {
            let raw = href.strip_prefix(WIKI_PREFIX).unwrap_or(href);
            match classify_link(raw) {
                LinkKind::Anchor | LinkKind::Other => {}
                LinkKind::External => {
                    let _ = tx.open_url(raw);
                }
                LinkKind::Absolute | LinkKind::Relative => {
                    let Some(target) = resolve_link(&id_click, raw) else {
                        return;
                    };
                    if is_reserved_id(&target) {
                        return;
                    }
                    if exists_click.get(&target) == Some(&false) {
                        open_new_dialog(st, &target, &target, tx);
                    } else {
                        let host = st.viewers.knowledge.active_host.clone();
                        open_doc(st, &target, &host, tx);
                    }
                }
            }
        })
        .build(&kit(cx));

    let paper = col()
        .key(format!("knowledge/doc/paper/{doc_id}"))
        .w_full()
        .max_w(800.0)
        .min_w(0.0)
        .fill(t.card)
        .border(1.0, t.border_subtle)
        .radius(12.0)
        .px(if cx.window_width() >= 768.0 { 36.0 } else { 20.0 })
        .py(if cx.window_width() >= 768.0 { 32.0 } else { 20.0 })
        .child(header)
        .child(col().w_full().min_w(0.0).child(md));

    col()
        .key(format!("knowledge/doc/canvas/{doc_id}"))
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(t.background)
        .padding(pad)
        .items_center()
        .scroll(ScrollSpec::default())
        .child(paper)
}

/// Extract `[[target]]` and `[[target|label]]` wiki-links from a plain-text prose run so
/// `rune_kit::Markdown::text_links` turns them into clickable inline links.
fn extract_wiki_links(run: &str) -> Vec<TextLink> {
    let mut out = Vec::new();
    let bytes = run.as_bytes();
    let mut i = 0;
    while i + 3 < bytes.len() {
        if bytes[i] == b'[' && bytes[i + 1] == b'[' {
            let content_start = i + 2;
            if let Some(rel_end) = run[content_start..].find("]]") {
                let inner = &run[content_start..content_start + rel_end];
                if !inner.is_empty() && !inner.contains('\n') && !inner.contains('[') {
                    let (raw_target, display) = match inner.split_once('|') {
                        Some((tgt, lbl)) => (tgt.trim(), lbl.trim()),
                        None => (inner.trim(), inner.trim()),
                    };
                    if !raw_target.is_empty() {
                        let end = content_start + rel_end + 2;
                        let label = if display.is_empty() {
                            raw_target
                        } else {
                            display
                        };
                        out.push(
                            TextLink::new(i..end, format!("{WIKI_PREFIX}{raw_target}"))
                                .text(label.to_owned()),
                        );
                        i = end;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Read-only historical snapshot viewer (`Historical` in `Document.tsx:482-580`).
fn historical_view(
    s: &State,
    cx: &mut Cx<State>,
    id: &str,
    change: &str,
    snapshot: &str,
) -> El {
    let t = tok(cx);
    let k = &s.viewers.knowledge;
    let side = if snapshot == change { "After" } else { "Before" };
    let short_change: String = change.chars().take(7).collect();

    let mut summary = format!(
        "{}{}",
        if side == "After" {
            "As committed by "
        } else {
            "As it was before "
        },
        short_change
    );
    if let Some(rev) = &k.historical_change {
        summary.push_str(&format!(" · {} · {}", rev.change.time, rev.change.message));
    }

    let id_current = id.to_owned();
    let back_to_current = button(cx, "Back to current", ButtonVariant::Ghost, ButtonSize::Sm)
        .key("knowledge/doc/historical/current")
        .on_press(move |st: &mut State, tx: &mut Tx| {
            let host = st.viewers.knowledge.active_host.clone();
            open_doc(st, &id_current, &host, tx);
        });

    let header = col()
        .w_full()
        .min_w(0.0)
        .pb(16.0)
        .mb(24.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            row()
                .w_full()
                .flex_wrap()
                .items_center()
                .gap(8.0)
                .child(
                    text("Historical version")
                        .font(text_px(24.0, 32.0, weight::SEMIBOLD))
                        .color(t.foreground),
                )
                .child(badge(cx, side, BadgeVariant::Outline))
                .child(el().grow(1.0).min_w(0.0))
                .child(back_to_current),
        )
        .child(
            text(summary)
                .font(text_sm(weight::NORMAL))
                .color(t.fg_secondary)
                .wrap(),
        )
        .child(
            text(format!(
                "Read-only snapshot at {snapshot}. The current document may differ or no longer exist; Changes shows the diff, Restore lives there."
            ))
            .font(text_xs(weight::NORMAL))
            .color(t.fg_tertiary)
            .wrap(),
        );

    let mut inner = col()
        .w_full()
        .max_w(768.0)
        .min_w(0.0)
        .px(24.0)
        .py(16.0)
        .child(header);

    if k.historical_loading {
        inner = inner.child(
            col()
                .w_full()
                .gap(12.0)
                .child(skeleton_bar(t, 16.0, 0.75))
                .child(skeleton_bar(t, 16.0, 0.66))
                .child(skeleton_bar(t, 16.0, 0.5)),
        );
    } else if let Some(err) = &k.historical_error {
        let retry_id = id.to_owned();
        let retry_change = change.to_owned();
        let retry_snap = snapshot.to_owned();
        inner = inner.child(
            col()
                .w_full()
                .gap(8.0)
                .child(
                    text(err.clone())
                        .font(text_sm(weight::NORMAL))
                        .color(t.danger)
                        .wrap(),
                )
                .child(
                    button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Sm)
                        .key("knowledge/doc/historical/retry")
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            open_historical_snapshot(
                                st,
                                retry_id.clone(),
                                retry_change.clone(),
                                retry_snap.clone(),
                            );
                        }),
                ),
        );
    } else if let Some(hc) = &k.historical_text {
        inner = inner.child(
            text(hc.text.clone())
                .font(text_sm_mono(weight::NORMAL))
                .color(t.foreground)
                .wrap(),
        );
    }

    col()
        .key(format!("knowledge/doc/historical/{id}/{snapshot}"))
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec::default())
        .child(inner)
}

/// Delete confirmation AlertDialog (`Document.tsx:423-445`).
fn delete_dialog(cx: &mut Cx<State>, concept: &Concept, deleting: bool) -> El {
    let id = &concept.meta.id;
    let cited = concept.cited_by.len();
    let cite_sentence = match cited {
        0 => "Nothing links to this document.".to_owned(),
        1 => "1 document links here; those links will break.".to_owned(),
        n => format!("{n} documents link here; those links will break."),
    };
    let desc = format!("{cite_sentence} The file stays in history.");

    let content = col()
        .w_full()
        .gap(16.0)
        .child(dialog_header(vec![
            dialog_title(cx, Some("knowledge/delete-dialog/title"), format!("Delete {id}?")),
            dialog_description(cx, Some("knowledge/delete-dialog/desc"), desc),
        ]))
        .child(dialog_footer(
            cx,
            vec![
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::default()
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Default)
                        .disabled(deleting)
                        .key("knowledge/delete-dialog/cancel"),
                )
                .on_press(|st: &mut State, _tx: &mut Tx| {
                    st.viewers.knowledge.delete_confirm_open = false;
                }),
                button_with(
                    cx,
                    if deleting { "Deleting…" } else { "Delete" },
                    ButtonProps::default()
                        .variant(ButtonVariant::Destructive)
                        .size(ButtonSize::Default)
                        .disabled(deleting)
                        .key("knowledge/delete-dialog/confirm"),
                )
                .on_press(|st: &mut State, tx: &mut Tx| {
                    delete_active_doc(st, tx);
                }),
            ],
            DialogFooterProps::default(),
        ));

    dialog_with(
        cx,
        "knowledge/delete-dialog",
        true,
        content,
        DialogProps::default()
            .max_width(448.0)
            .show_close_button(false)
            .title_key("knowledge/delete-dialog/title")
            .description_key("knowledge/delete-dialog/desc")
            .on_close(|st: &mut State, _tx: &mut Tx| {
                if !st.viewers.knowledge.deleting {
                    st.viewers.knowledge.delete_confirm_open = false;
                }
            }),
    )
}

fn skeleton_bar(t: &Tok, h: f32, frac: f32) -> El {
    el().w(768.0 * frac).max_w(768.0).h(h).radius(6.0).fill(t.layer_2)
}
