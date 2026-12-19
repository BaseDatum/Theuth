//! Collapsible YAML frontmatter block with view mode, structured two-column edit form,
//! tag chips, free custom key rows, and raw YAML fallback.
//!
//! Ports `crates/desktop/ui/src/components/editor/FrontmatterBlock.tsx`
//! and `packages/documents/src/yaml.ts`.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{Cursor, Cx, El, Key, KeyEvent, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::theme::{radius, text_base, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeVariant, ButtonSize, ButtonVariant, SelectOption, badge, button, select,
};
use crate::viewers::editor::blocks::{self, DocBlock};

/// Recognized document types (`KNOWN_TYPES` in `FrontmatterBlock.tsx`).
pub const KNOWN_TYPES: &[&str] = &[
    "concept",
    "entity",
    "source",
    "note",
    "decision",
    "project",
    "person",
    "meeting",
    "board",
    "reference",
];

/// Parsed frontmatter header (`packages/documents/src/yaml.ts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedHeader {
    pub doc_type: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub scope: Option<String>,
    pub source: Option<String>,
    pub timestamp: Option<String>,
    /// Free user-defined `(key, value)` pairs preserving order.
    pub extra: Vec<(String, String)>,
    /// Set if the YAML contains nested/block constructs outside the flat subset.
    pub raw_fallback: bool,
}

#[derive(Clone, Debug, Default)]
struct FrontmatterUiState {
    collapsed: bool,
    editing: bool,
    raw_mode: bool,
    active_field: Option<String>,
    draft_header: ParsedHeader,
    draft_raw: String,
    tag_input: String,
    new_key_input: String,
    new_val_input: String,
    synced_yaml: String,
}

thread_local! {
    static FM_UI: RefCell<HashMap<String, FrontmatterUiState>> = RefCell::new(HashMap::new());
}

fn fm_key(doc_id: &str, block_id: &str) -> String {
    format!("{doc_id}::{block_id}")
}

fn get_ui(key: &str, current_yaml: &str) -> FrontmatterUiState {
    FM_UI.with(|m| {
        let map = m.borrow();
        if let Some(st) = map.get(key) {
            if st.editing || st.synced_yaml == current_yaml {
                return st.clone();
            }
            let mut updated = st.clone();
            updated.draft_header = parse_header(current_yaml);
            updated.draft_raw = current_yaml.to_owned();
            updated.synced_yaml = current_yaml.to_owned();
            return updated;
        }
        let parsed = parse_header(current_yaml);
        FrontmatterUiState {
            collapsed: false,
            editing: false,
            raw_mode: parsed.raw_fallback,
            active_field: None,
            draft_header: parsed,
            draft_raw: current_yaml.to_owned(),
            tag_input: String::new(),
            new_key_input: String::new(),
            new_val_input: String::new(),
            synced_yaml: current_yaml.to_owned(),
        }
    })
}

fn update_ui(s: &mut State, key: &str, current_yaml: &str, f: impl FnOnce(&mut FrontmatterUiState)) {
    let mut st = get_ui(key, current_yaml);
    f(&mut st);
    FM_UI.with(|m| {
        m.borrow_mut().insert(key.to_owned(), st);
    });
    let rev = s.ui.highlighted_index("editor-fm-rev");
    s.ui.set_highlighted_index("editor-fm-rev", rev.wrapping_add(1));
}

// ---------------------------------------------------------------------------
// YAML subset parser & emitter (`packages/documents/src/yaml.ts`)
// ---------------------------------------------------------------------------

pub fn unquote_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("''", "'");
    }
    s.to_owned()
}

pub fn emit_scalar(val: &str) -> String {
    let needs_quote = val.is_empty()
        || val.starts_with(' ')
        || val.ends_with(' ')
        || val.contains(':')
        || val.contains('#')
        || val.contains('\n')
        || val.contains('"')
        || val.contains('\'')
        || val.starts_with('[')
        || val.starts_with('{')
        || val.starts_with('-')
        || matches!(
            val.to_ascii_lowercase().as_str(),
            "true" | "false" | "null" | "~" | "yes" | "no"
        );
    if !needs_quote {
        return val.to_owned();
    }
    let escaped = val
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
    format!("\"{escaped}\"")
}

/// Split a YAML flow array `[a, "b, c", d]` into unquoted items (`splitFlow`).
pub fn split_flow(inner: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    for c in inner.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        if c == '\\' && in_double {
            cur.push(c);
            escaped = true;
            continue;
        }
        if c == '"' && !in_single {
            in_double = !in_double;
            cur.push(c);
            continue;
        }
        if c == '\'' && !in_double {
            in_single = !in_single;
            cur.push(c);
            continue;
        }
        if c == ',' && !in_single && !in_double {
            let item = unquote_scalar(&cur);
            if !item.is_empty() {
                out.push(item);
            }
            cur.clear();
            continue;
        }
        cur.push(c);
    }
    let last = unquote_scalar(&cur);
    if !last.is_empty() {
        out.push(last);
    }
    out
}

/// Parse flat YAML frontmatter text into `ParsedHeader`.
pub fn parse_header(yaml: &str) -> ParsedHeader {
    let mut header = ParsedHeader::default();
    let lines: Vec<&str> = yaml.lines().collect();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" {
            i += 1;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            // Indented block outside list context -> mark raw fallback.
            header.raw_fallback = true;
            i += 1;
            continue;
        }
        let Some((raw_k, raw_v)) = line.split_once(':') else {
            header.raw_fallback = true;
            i += 1;
            continue;
        };
        let key = raw_k.trim();
        let val = raw_v.trim();

        // Check for block list on subsequent indented `- item` lines
        if val.is_empty() {
            let mut list_items = Vec::new();
            let mut j = i + 1;
            while j < lines.len() {
                let next_trimmed = lines[j].trim();
                if let Some(rest) = next_trimmed.strip_prefix("- ") {
                    list_items.push(unquote_scalar(rest));
                    j += 1;
                } else if next_trimmed.is_empty() {
                    j += 1;
                } else {
                    break;
                }
            }
            if !list_items.is_empty() {
                if key == "tags" {
                    header.tags = list_items;
                } else {
                    header.extra.push((key.to_owned(), list_items.join(", ")));
                }
                i = j;
                continue;
            }
        }

        if key == "tags" {
            if val.starts_with('[') && val.ends_with(']') {
                header.tags = split_flow(&val[1..val.len() - 1]);
            } else if !val.is_empty() {
                header.tags = split_flow(val);
            }
            i += 1;
            continue;
        }

        let unquoted = unquote_scalar(val);
        match key {
            "type" => {
                if !unquoted.is_empty() {
                    header.doc_type = Some(unquoted);
                }
            }
            "title" => {
                if !unquoted.is_empty() {
                    header.title = Some(unquoted);
                }
            }
            "description" => {
                if !unquoted.is_empty() {
                    header.description = Some(unquoted);
                }
            }
            "scope" => {
                if !unquoted.is_empty() {
                    header.scope = Some(unquoted);
                }
            }
            "source" => {
                if !unquoted.is_empty() {
                    header.source = Some(unquoted);
                }
            }
            "timestamp" | "created" | "updated" => {
                if key == "timestamp" {
                    if !unquoted.is_empty() {
                        header.timestamp = Some(unquoted);
                    }
                } else {
                    header.extra.push((key.to_owned(), unquoted));
                }
            }
            _ => {
                if !key.is_empty() {
                    header.extra.push((key.to_owned(), unquoted));
                }
            }
        }
        i += 1;
    }

    header
}

/// Emit `ParsedHeader` back into canonical YAML (`emitHeader`).
pub fn emit_header(h: &ParsedHeader) -> String {
    let mut lines = Vec::new();
    if let Some(ref t) = h.doc_type {
        if !t.trim().is_empty() {
            lines.push(format!("type: {}", emit_scalar(t.trim())));
        }
    }
    if let Some(ref title) = h.title {
        if !title.trim().is_empty() {
            lines.push(format!("title: {}", emit_scalar(title.trim())));
        }
    }
    if let Some(ref desc) = h.description {
        if !desc.trim().is_empty() {
            lines.push(format!("description: {}", emit_scalar(desc.trim())));
        }
    }
    if !h.tags.is_empty() {
        let joined: Vec<String> = h.tags.iter().map(|t| emit_scalar(t.trim())).collect();
        lines.push(format!("tags: [{}]", joined.join(", ")));
    }
    if let Some(ref scope) = h.scope {
        if !scope.trim().is_empty() {
            lines.push(format!("scope: {}", emit_scalar(scope.trim())));
        }
    }
    if let Some(ref source) = h.source {
        if !source.trim().is_empty() {
            lines.push(format!("source: {}", emit_scalar(source.trim())));
        }
    }
    if let Some(ref ts) = h.timestamp {
        if !ts.trim().is_empty() {
            lines.push(format!("timestamp: {}", emit_scalar(ts.trim())));
        }
    }
    for (k, v) in &h.extra {
        let kt = k.trim();
        if !kt.is_empty() {
            lines.push(format!("{kt}: {}", emit_scalar(v.trim())));
        }
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

/// Frozen seam (`CONTRACT.md`): render collapsible YAML frontmatter block.
pub fn view(s: &State, cx: &mut Cx<State>, doc_id: &str, block: &DocBlock) -> El {
    let _rev = s.ui.highlighted_index("editor-fm-rev");
    let t = tok(cx);
    let key = fm_key(doc_id, &block.id);
    let ui = get_ui(&key, &block.text);

    let card = col()
        .key(format!("editor-fm-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .radius(radius::LG)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .hover_group();

    if ui.editing {
        return card.child(view_edit_form(s, cx, doc_id, block, &key, &ui));
    }

    let parsed = parse_header(&block.text);
    let mut header_bar = row()
        .key(format!("editor-fm-hdr-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(12.0)
        .py(8.0);

    // Left: collapse chevron + type badge + title
    let k_toggle = key.clone();
    let yaml_toggle = block.text.clone();
    let mut left = row()
        .items_center()
        .gap(8.0)
        .grow(1.0)
        .min_w(0.0)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            update_ui(s2, &k_toggle, &yaml_toggle, |u| {
                u.collapsed = !u.collapsed;
            });
            tx.instant();
        });

    left = left.child(if ui.collapsed {
        icons::chevron_right(13.0, t.fg_tertiary)
    } else {
        icons::chevron_down(13.0, t.fg_tertiary)
    });

    if let Some(ref dtype) = parsed.doc_type {
        left = left.child(badge(cx, dtype.clone(), BadgeVariant::Secondary));
    } else {
        // Missing `type` badge matches React `type?` amber hint.
        left = left.child(
            row()
                .px(6.0)
                .py(1.0)
                .radius(radius::SM)
                .fill(t.bg_layer_2)
                .border(1.0, t.status_warning_fg)
                .child(text("type?").font(text_xs_mono(weight::MEDIUM)).color(t.status_warning_fg)),
        );
    }

    let title_str = parsed
        .title
        .clone()
        .unwrap_or_else(|| "Frontmatter".to_owned());
    left = left.child(
        text(title_str).font(text_base(weight::SEMIBOLD)).color(t.fg_primary)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );

    // Right: hover-revealed Edit pencil button
    let k_edit = key.clone();
    let yaml_edit = block.text.clone();
    let edit_btn = button(
        cx,
        icons::pencil(12.0, t.fg_secondary),
        ButtonVariant::Ghost,
        ButtonSize::IconXs,
    )
    .key(format!("editor-fm-edit-btn-{doc_id}-{}", block.id))
    .group_opacity(0.0, 1.0)
    .on_press(move |s2: &mut State, tx: &mut Tx| {
        update_ui(s2, &k_edit, &yaml_edit, |u| {
            u.editing = true;
            u.collapsed = false;
            u.draft_header = parse_header(&yaml_edit);
            u.draft_raw = yaml_edit.clone();
            u.raw_mode = u.draft_header.raw_fallback;
        });
        tx.instant();
    });

    header_bar = header_bar.child(left).child(edit_btn);

    let k_dbl = key.clone();
    let yaml_dbl = block.text.clone();
    let mut body_wrap = card.child(header_bar).on_double_press(move |s2: &mut State, tx: &mut Tx| {
        update_ui(s2, &k_dbl, &yaml_dbl, |u| {
            u.editing = true;
            u.collapsed = false;
            u.draft_header = parse_header(&yaml_dbl);
            u.draft_raw = yaml_dbl.clone();
            u.raw_mode = u.draft_header.raw_fallback;
        });
        tx.instant();
    });

    if ui.collapsed {
        return body_wrap;
    }

    let mut details = col()
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .pb(10.0)
        .gap(6.0);

    if let Some(ref desc) = parsed.description {
        details = details.child(
            text(desc).font(text_xs(weight::NORMAL)).color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    if !parsed.tags.is_empty() {
        let mut tag_row = row().w_full().flex_wrap().gap(5.0);
        for (i, tag) in parsed.tags.iter().enumerate() {
            tag_row = tag_row.child(
                row()
                    .key(format!("editor-fm-tag-{doc_id}-{}-{i}", block.id))
                    .px(6.0)
                    .py(1.0)
                    .radius(radius::FULL)
                    .fill(t.bg_layer_2)
                    .border(1.0, t.border_subtle)
                    .child(text(format!("#{tag}")).font(text_xs(weight::MEDIUM)).color(t.fg_secondary)),
            );
        }
        details = details.child(tag_row);
    }

    // Meta line: `scope · source · timestamp`
    let mut meta_parts = Vec::new();
    if let Some(ref sc) = parsed.scope {
        meta_parts.push(sc.clone());
    }
    if let Some(ref src) = parsed.source {
        meta_parts.push(src.clone());
    }
    if let Some(ref ts) = parsed.timestamp {
        meta_parts.push(ts.clone());
    }
    if !meta_parts.is_empty() {
        details = details.child(
            text(meta_parts.join(" · ")).font(text_xs_mono(weight::NORMAL)).color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    // Free custom key-value rows
    if !parsed.extra.is_empty() {
        let mut kv_col = col()
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .pt(4.0);
        for (i, (k, v)) in parsed.extra.iter().enumerate() {
            kv_col = kv_col.child(
                row()
                    .key(format!("editor-fm-kv-{doc_id}-{}-{i}", block.id))
                    .w_full()
                    .min_w(0.0)
                    .items_center()
                    .gap(10.0)
                    .child(
                        text(k).font(text_xs_mono(weight::MEDIUM)).color(t.fg_tertiary)
                            .w(110.0)
                            .truncate(),
                    )
                    .child(
                        text(v).font(text_xs(weight::NORMAL)).color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
        }
        details = details.child(kv_col);
    }

    if parsed.raw_fallback {
        details = details.child(
            col()
                .w_full()
                .padding(8.0)
                .radius(radius::MD)
                .fill(t.bg_layer_2)
                .child(
                    text(&block.text).font(text_xs_mono(weight::NORMAL)).color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    body_wrap = body_wrap.child(details);
    body_wrap
}

fn view_edit_form(
    s: &State,
    cx: &mut Cx<State>,
    doc_id: &str,
    block: &DocBlock,
    key: &str,
    ui: &FrontmatterUiState,
) -> El {
    let t = tok(cx);
    let mut form = col()
        .key(format!("editor-fm-form-{doc_id}-{}", block.id))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(8.0);

    // Top bar: label + Raw/Fields toggle + Done button
    let k_raw = key.to_owned();
    let yaml_raw = block.text.clone();
    let raw_toggle = button(
        cx,
        if ui.raw_mode { "Fields" } else { "Raw YAML" },
        ButtonVariant::Ghost,
        ButtonSize::Xs,
    )
    .key(format!("editor-fm-raw-toggle-{doc_id}-{}", block.id))
    .on_press(move |s2: &mut State, tx: &mut Tx| {
        update_ui(s2, &k_raw, &yaml_raw, |u| {
            if u.raw_mode {
                u.draft_header = parse_header(&u.draft_raw);
                u.raw_mode = false;
            } else {
                u.draft_raw = emit_header(&u.draft_header);
                u.raw_mode = true;
            }
        });
        tx.instant();
    });

    let k_done = key.to_owned();
    let yaml_done = block.text.clone();
    let d_done = doc_id.to_owned();
    let b_done = block.id.clone();
    let done_btn = button(cx, "Done", ButtonVariant::Secondary, ButtonSize::Xs)
        .key(format!("editor-fm-done-{doc_id}-{}", block.id))
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            let cur = get_ui(&k_done, &yaml_done);
            let next_yaml = if cur.raw_mode {
                cur.draft_raw.clone()
            } else {
                emit_header(&cur.draft_header)
            };
            update_ui(s2, &k_done, &next_yaml, |u| {
                u.editing = false;
                u.active_field = None;
                u.synced_yaml = next_yaml.clone();
            });
            blocks::update_frontmatter_yaml(s2, &d_done, &b_done, next_yaml, tx);
        });

    form = form.child(
        row()
            .w_full()
            .items_center()
            .justify_between()
            .child(text("Properties").font(text_xs_mono(weight::SEMIBOLD)).color(t.fg_secondary))
            .child(row().items_center().gap(6.0).child(raw_toggle).child(done_btn)),
    );

    if ui.raw_mode {
        let k_ed = key.to_owned();
        let yaml_ed = block.text.clone();
        let raw_field_key = format!("editor-fm-raw-input-{doc_id}-{}", block.id);
        let is_active = ui.active_field.as_deref() == Some("raw");
        let fk_focus = raw_field_key.clone();
        let k_f = key.to_owned();
        let y_f = block.text.clone();
        let k_p = key.to_owned();
        let y_p = block.text.clone();

        let raw_box = col()
            .key(raw_field_key)
            .w_full()
            .min_h(96.0)
            .padding(8.0)
            .radius(radius::MD)
            .fill(t.bg_layer_2)
            .border(1.0, if is_active { t.ring } else { t.border_default })
            .focusable(true)
            .cursor(Cursor::Text)
            .child(
                text(if ui.draft_raw.is_empty() {
                        "key: value"
                    } else {
                        ui.draft_raw.as_str()
                    }).font(text_xs_mono(weight::NORMAL)).color(if ui.draft_raw.is_empty() {
                        t.fg_tertiary
                    } else {
                        t.fg_primary
                    })
                .w_full()
                .wrap(),
            )
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                update_ui(s2, &k_f, &y_f, |u| u.active_field = Some("raw".to_owned()));
                tx.focus(fk_focus.clone(), true);
            })
            .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
                update_ui(s2, &k_p, &y_p, |u| u.draft_raw.push_str(pasted));
                tx.instant();
            })
            .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                    update_ui(s2, &k_ed, &yaml_ed, |u| u.draft_raw.push_str(ch));
                    tx.instant();
                    true
                }
                Key::Enter => {
                    update_ui(s2, &k_ed, &yaml_ed, |u| u.draft_raw.push('\n'));
                    tx.instant();
                    true
                }
                Key::Backspace => {
                    update_ui(s2, &k_ed, &yaml_ed, |u| {
                        u.draft_raw.pop();
                    });
                    tx.instant();
                    true
                }
                _ => false,
            });
        return form.child(raw_box);
    }

    // Structured two-column fields
    // 1. Type selector
    let type_options: Vec<SelectOption> = KNOWN_TYPES
        .iter()
        .map(|&ty| SelectOption::new(ty, ty))
        .collect();
    let k_type = key.to_owned();
    let y_type = block.text.clone();
    let type_sel = select(
        s,
        cx,
        format!("editor-fm-type-{doc_id}-{}", block.id),
        ui.draft_header.doc_type.as_deref(),
        type_options,
        move |s2, val, tx| {
            update_ui(s2, &k_type, &y_type, |u| {
                u.draft_header.doc_type = Some(val);
            });
            tx.instant();
        },
    );
    form = form.child(
        row()
            .w_full()
            .items_center()
            .gap(10.0)
            .child(text("type").font(text_xs_mono(weight::MEDIUM)).color(t.fg_tertiary).w(104.0))
            .child(col().grow(1.0).min_w(0.0).child(type_sel)),
    );

    // 2. Title, Description, Scope editable rows
    form = form.child(editable_scalar_row(
        cx,
        doc_id,
        &block.id,
        key,
        &block.text,
        "title",
        ui.draft_header.title.as_deref().unwrap_or(""),
        "Document title",
        ui.active_field.as_deref() == Some("title"),
    ));
    form = form.child(editable_scalar_row(
        cx,
        doc_id,
        &block.id,
        key,
        &block.text,
        "description",
        ui.draft_header.description.as_deref().unwrap_or(""),
        "Short summary",
        ui.active_field.as_deref() == Some("description"),
    ));
    form = form.child(editable_scalar_row(
        cx,
        doc_id,
        &block.id,
        key,
        &block.text,
        "scope",
        ui.draft_header.scope.as_deref().unwrap_or(""),
        "Project or workspace scope",
        ui.active_field.as_deref() == Some("scope"),
    ));

    // 3. Interactive tags chip editor
    let mut tags_wrap = row().w_full().flex_wrap().items_center().gap(5.0);
    for (idx, tag) in ui.draft_header.tags.iter().enumerate() {
        let k_rm = key.to_owned();
        let y_rm = block.text.clone();
        tags_wrap = tags_wrap.child(
            row()
                .key(format!("editor-fm-ed-tag-{doc_id}-{}-{idx}", block.id))
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(radius::FULL)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .child(text(tag).font(text_xs(weight::MEDIUM)).color(t.fg_primary))
                .child(
                    el()
                        .cursor(Cursor::Pointer)
                        .child(icons::x(10.0, t.fg_tertiary))
                        .on_press(move |s2: &mut State, tx: &mut Tx| {
                            update_ui(s2, &k_rm, &y_rm, |u| {
                                if idx < u.draft_header.tags.len() {
                                    u.draft_header.tags.remove(idx);
                                }
                            });
                            tx.instant();
                        }),
                ),
        );
    }

    // Inline "+ tag" input chip
    let tag_field_key = format!("editor-fm-tag-in-{doc_id}-{}", block.id);
    let tag_active = ui.active_field.as_deref() == Some("tag_input");
    let tfk = tag_field_key.clone();
    let k_tf = key.to_owned();
    let y_tf = block.text.clone();
    let k_tk = key.to_owned();
    let y_tk = block.text.clone();

    let tag_input_el = row()
        .key(tag_field_key)
        .min_w(88.0)
        .px(6.0)
        .py(2.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2)
        .border(1.0, if tag_active { t.ring } else { t.border_subtle })
        .focusable(true)
        .cursor(Cursor::Text)
        .child(text(if ui.tag_input.is_empty() {
                "add tag…"
            } else {
                ui.tag_input.as_str()
            }).font(text_xs(weight::NORMAL)).color(if ui.tag_input.is_empty() {
                t.fg_tertiary
            } else {
                t.fg_primary
            }))
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            update_ui(s2, &k_tf, &y_tf, |u| {
                u.active_field = Some("tag_input".to_owned());
            });
            tx.focus(tfk.clone(), true);
        })
        .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
            Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                if ch == "," {
                    update_ui(s2, &k_tk, &y_tk, |u| commit_tag_input(u));
                } else {
                    update_ui(s2, &k_tk, &y_tk, |u| u.tag_input.push_str(ch));
                }
                tx.instant();
                true
            }
            Key::Enter => {
                update_ui(s2, &k_tk, &y_tk, |u| commit_tag_input(u));
                tx.instant();
                true
            }
            Key::Backspace => {
                update_ui(s2, &k_tk, &y_tk, |u| {
                    if u.tag_input.pop().is_none() {
                        u.draft_header.tags.pop();
                    }
                });
                tx.instant();
                true
            }
            _ => false,
        });
    tags_wrap = tags_wrap.child(tag_input_el);

    form = form.child(
        row()
            .w_full()
            .items_start()
            .gap(10.0)
            .child(text("tags").font(text_xs_mono(weight::MEDIUM)).color(t.fg_tertiary).w(104.0).pt(2.0))
            .child(col().grow(1.0).min_w(0.0).child(tags_wrap)),
    );

    // 4. Read-only provenance fields (`source`, `timestamp`) when present
    if let Some(ref src) = ui.draft_header.source {
        form = form.child(readonly_meta_row(cx, "source", src));
    }
    if let Some(ref ts) = ui.draft_header.timestamp {
        form = form.child(readonly_meta_row(cx, "timestamp", ts));
    }

    // 5. Free custom rows
    for (idx, (k_name, k_val)) in ui.draft_header.extra.iter().enumerate() {
        let k_del = key.to_owned();
        let y_del = block.text.clone();
        let field_tag = format!("extra:{idx}");
        let is_act = ui.active_field.as_deref() == Some(field_tag.as_str());
        let val_el_key = format!("editor-fm-extra-{doc_id}-{}-{idx}", block.id);
        let vek = val_el_key.clone();
        let k_ef = key.to_owned();
        let y_ef = block.text.clone();
        let k_ek = key.to_owned();
        let y_ek = block.text.clone();
        let ft_press = field_tag.clone();

        let val_box = row()
            .key(val_el_key)
            .grow(1.0)
            .min_w(0.0)
            .px(8.0)
            .py(4.0)
            .radius(radius::SM)
            .fill(t.bg_layer_2)
            .border(1.0, if is_act { t.ring } else { t.border_subtle })
            .focusable(true)
            .cursor(Cursor::Text)
            .child(
                text(k_val).font(text_xs(weight::NORMAL)).color(t.fg_primary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .on_press(move |s2: &mut State, tx: &mut Tx| {
                update_ui(s2, &k_ef, &y_ef, |u| {
                    u.active_field = Some(ft_press.clone());
                });
                tx.focus(vek.clone(), true);
            })
            .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
                Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                    update_ui(s2, &k_ek, &y_ek, |u| {
                        if let Some((_, v)) = u.draft_header.extra.get_mut(idx) {
                            v.push_str(ch);
                        }
                    });
                    tx.instant();
                    true
                }
                Key::Backspace => {
                    update_ui(s2, &k_ek, &y_ek, |u| {
                        if let Some((_, v)) = u.draft_header.extra.get_mut(idx) {
                            v.pop();
                        }
                    });
                    tx.instant();
                    true
                }
                _ => false,
            });

        form = form.child(
            row()
                .key(format!("editor-fm-extra-row-{doc_id}-{}-{idx}", block.id))
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    text(k_name).font(text_xs_mono(weight::MEDIUM)).color(t.fg_tertiary)
                        .w(104.0)
                        .truncate(),
                )
                .child(val_box)
                .child(
                    button(
                        cx,
                        icons::x(11.0, t.fg_tertiary),
                        ButtonVariant::Ghost,
                        ButtonSize::IconXs,
                    )
                    .key(format!("editor-fm-extra-del-{doc_id}-{}-{idx}", block.id))
                    .on_press(move |s2: &mut State, tx: &mut Tx| {
                        update_ui(s2, &k_del, &y_del, |u| {
                            if idx < u.draft_header.extra.len() {
                                u.draft_header.extra.remove(idx);
                            }
                        });
                        tx.instant();
                    }),
                ),
        );
    }

    // 6. "+ add key" row
    let k_add = key.to_owned();
    let y_add = block.text.clone();
    let add_btn = button(
        cx,
        row()
            .items_center()
            .gap(4.0)
            .child(icons::plus(11.0, t.fg_secondary))
            .child(text("add key").font(text_xs(weight::MEDIUM)).color(t.fg_secondary)),
        ButtonVariant::Ghost,
        ButtonSize::Xs,
    )
    .key(format!("editor-fm-add-key-{doc_id}-{}", block.id))
    .on_press(move |s2: &mut State, tx: &mut Tx| {
        update_ui(s2, &k_add, &y_add, |u| {
            let n = u.draft_header.extra.len() + 1;
            u.draft_header
                .extra
                .push((format!("key_{n}"), String::new()));
            let idx = u.draft_header.extra.len().saturating_sub(1);
            u.active_field = Some(format!("extra:{idx}"));
        });
        tx.instant();
    });

    form = form.child(row().w_full().pt(2.0).child(add_btn));
    form
}

fn commit_tag_input(u: &mut FrontmatterUiState) {
    let cleaned = u.tag_input.trim().trim_start_matches('#').to_owned();
    if !cleaned.is_empty() && !u.draft_header.tags.iter().any(|t| t == &cleaned) {
        u.draft_header.tags.push(cleaned);
    }
    u.tag_input.clear();
}

#[allow(clippy::too_many_arguments)]
fn editable_scalar_row(
    cx: &Cx<State>,
    doc_id: &str,
    block_id: &str,
    fm_key: &str,
    current_yaml: &str,
    field: &'static str,
    value: &str,
    placeholder: &str,
    active: bool,
) -> El {
    let t = tok(cx);
    let el_key = format!("editor-fm-field-{doc_id}-{block_id}-{field}");
    let el_key_focus = el_key.clone();
    let k_p = fm_key.to_owned();
    let y_p = current_yaml.to_owned();
    let k_k = fm_key.to_owned();
    let y_k = current_yaml.to_owned();
    let k_paste = fm_key.to_owned();
    let y_paste = current_yaml.to_owned();

    let input_box = row()
        .key(el_key)
        .grow(1.0)
        .min_w(0.0)
        .px(8.0)
        .py(4.0)
        .radius(radius::SM)
        .fill(t.bg_layer_2)
        .border(1.0, if active { t.ring } else { t.border_subtle })
        .focusable(true)
        .cursor(Cursor::Text)
        .child(
            text(if value.is_empty() { placeholder } else { value }).font(text_xs(weight::NORMAL)).color(if value.is_empty() {
                    t.fg_tertiary
                } else {
                    t.fg_primary
                })
            .truncate()
            .grow(1.0)
            .min_w(0.0),
        )
        .on_press(move |s2: &mut State, tx: &mut Tx| {
            update_ui(s2, &k_p, &y_p, |u| {
                u.active_field = Some(field.to_owned());
            });
            tx.focus(el_key_focus.clone(), true);
        })
        .on_paste(move |s2: &mut State, pasted: &str, tx: &mut Tx| {
            let clean = pasted.replace(['\r', '\n'], " ");
            update_ui(s2, &k_paste, &y_paste, |u| {
                let slot = scalar_slot_mut(&mut u.draft_header, field);
                let mut cur = slot.take().unwrap_or_default();
                cur.push_str(&clean);
                *slot = if cur.is_empty() { None } else { Some(cur) };
            });
            tx.instant();
        })
        .on_key(move |s2: &mut State, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
            Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                update_ui(s2, &k_k, &y_k, |u| {
                    let slot = scalar_slot_mut(&mut u.draft_header, field);
                    let mut cur = slot.take().unwrap_or_default();
                    cur.push_str(ch);
                    *slot = Some(cur);
                });
                tx.instant();
                true
            }
            Key::Backspace => {
                update_ui(s2, &k_k, &y_k, |u| {
                    let slot = scalar_slot_mut(&mut u.draft_header, field);
                    if let Some(mut cur) = slot.take() {
                        cur.pop();
                        *slot = if cur.is_empty() { None } else { Some(cur) };
                    }
                });
                tx.instant();
                true
            }
            _ => false,
        });

    row()
        .w_full()
        .items_center()
        .gap(10.0)
        .child(text(field).font(text_xs_mono(weight::MEDIUM)).color(t.fg_tertiary).w(104.0))
        .child(input_box)
}

fn scalar_slot_mut<'a>(h: &'a mut ParsedHeader, field: &str) -> &'a mut Option<String> {
    match field {
        "title" => &mut h.title,
        "description" => &mut h.description,
        "scope" => &mut h.scope,
        _ => &mut h.title,
    }
}

fn readonly_meta_row(cx: &Cx<State>, label: &str, val: &str) -> El {
    let t = tok(cx);
    row()
        .w_full()
        .items_center()
        .gap(10.0)
        .child(text(label).font(text_xs_mono(weight::MEDIUM)).color(t.fg_tertiary).w(104.0))
        .child(
            text(val).font(text_xs_mono(weight::NORMAL)).color(t.fg_secondary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}
