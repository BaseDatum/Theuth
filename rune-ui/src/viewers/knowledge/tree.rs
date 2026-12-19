//! Knowledge hierarchical directory tree sidebar (`Tree.tsx`).
//!
//! Renders collapsible folder nodes (with item counts) and document rows (with title, dreaming
//! `StatusBadge`, and outline `type` badge), plus loading skeletons, error retry, and empty state.
//!
//! Virtualized via `El::virtual_rows` so large real-world knowledge stores (10k+ docs) render
//! in O(visible rows) with zero per-frame tree rebuilds.
//!
//! Owned by lane `viewer-knowledge`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use rune::{Color, Cursor, Cx, El, GrowthSpec, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::theme::{Tok, text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonSize, ButtonVariant, button};
use crate::wire::types::{Concept, Meta};

use super::status::{changed_by_dreaming, status_badge_tok, type_badge_tok};
use super::{fetch_list, open_doc, toggle_dir};

const ESTIMATED_ROW_HEIGHT: f32 = 46.0;

/// One flattened visible row in the Knowledge directory tree.
#[derive(Clone, Debug)]
pub enum FlatTreeRow {
    Dir {
        key: String,
        name: String,
        full_path: String,
        depth: usize,
        count: usize,
        expanded: bool,
    },
    Doc {
        key: String,
        id: String,
        label: String,
        depth: usize,
        meta: Meta,
    },
}

impl FlatTreeRow {
    pub fn key(&self) -> &str {
        match self {
            Self::Dir { key, .. } | Self::Doc { key, .. } => key.as_str(),
        }
    }
}

struct DirNode<'a> {
    name: String,
    full_path: String,
    dirs: BTreeMap<String, DirNode<'a>>,
    docs: Vec<&'a Meta>,
    count: usize,
}

impl<'a> DirNode<'a> {
    fn new(name: String, full_path: String) -> Self {
        Self {
            name,
            full_path,
            dirs: BTreeMap::new(),
            docs: Vec::new(),
            count: 0,
        }
    }
}

/// Build directory hierarchy from concept id path segments (`build` in `Tree.tsx`).
fn build_tree<'a>(mut metas: Vec<&'a Meta>) -> DirNode<'a> {
    metas.sort_by(|a, b| a.id.cmp(&b.id));
    let mut root = DirNode::new(String::new(), String::new());
    for m in metas {
        let mut cur = &mut root;
        cur.count += 1;
        if let Some((dir_part, _leaf)) = m.id.rsplit_once('/') {
            let mut acc = String::with_capacity(dir_part.len());
            for seg in dir_part.split('/') {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(seg);
                cur = cur
                    .dirs
                    .entry(seg.to_owned())
                    .or_insert_with(|| DirNode::new(seg.to_owned(), acc.clone()));
                cur.count += 1;
            }
        }
        cur.docs.push(m);
    }
    root
}

fn dir_expanded(
    expanded_dirs: &BTreeSet<String>,
    collapsed_dirs: &BTreeSet<String>,
    dirs_seeded: bool,
    dir_path: &str,
) -> bool {
    if collapsed_dirs.contains(dir_path) {
        return false;
    }
    if expanded_dirs.contains(dir_path) {
        return true;
    }
    !dirs_seeded && expanded_dirs.is_empty()
}

fn flatten_dir(
    dir: &DirNode<'_>,
    depth: usize,
    expanded_dirs: &BTreeSet<String>,
    collapsed_dirs: &BTreeSet<String>,
    dirs_seeded: bool,
    out: &mut Vec<FlatTreeRow>,
) {
    for child_dir in dir.dirs.values() {
        let expanded = dir_expanded(
            expanded_dirs,
            collapsed_dirs,
            dirs_seeded,
            &child_dir.full_path,
        );
        out.push(FlatTreeRow::Dir {
            key: format!("knowledge/dir/{}", child_dir.full_path),
            name: child_dir.name.clone(),
            full_path: child_dir.full_path.clone(),
            depth,
            count: child_dir.count,
            expanded,
        });
        if expanded {
            flatten_dir(
                child_dir,
                depth + 1,
                expanded_dirs,
                collapsed_dirs,
                dirs_seeded,
                out,
            );
        }
    }

    for meta in &dir.docs {
        let fallback_slug = meta.id.rsplit('/').next().unwrap_or(meta.id.as_str());
        let label = if meta.title.trim().is_empty() {
            fallback_slug.to_owned()
        } else {
            meta.title.clone()
        };
        out.push(FlatTreeRow::Doc {
            key: format!("knowledge/doc/{}", meta.id),
            id: meta.id.clone(),
            label,
            depth,
            meta: (*meta).clone(),
        });
    }
}

/// Flatten all visible folder and document rows for `El::virtual_rows`.
pub fn flatten_tree(
    docs: &[Concept],
    dreaming_only: bool,
    expanded_dirs: &BTreeSet<String>,
    collapsed_dirs: &BTreeSet<String>,
    dirs_seeded: bool,
) -> Vec<FlatTreeRow> {
    let metas: Vec<&Meta> = docs
        .iter()
        .map(|c| &c.meta)
        .filter(|m| !dreaming_only || changed_by_dreaming(m))
        .collect();
    if metas.is_empty() {
        return Vec::new();
    }
    let root = build_tree(metas);
    let mut out = Vec::with_capacity(root.count.min(1024));
    flatten_dir(
        &root,
        0,
        expanded_dirs,
        collapsed_dirs,
        dirs_seeded,
        &mut out,
    );
    out
}

fn render_flat_row(
    t: Tok,
    row_item: &FlatTreeRow,
    active: Option<&str>,
    host: &ViewHost,
) -> El {
    match row_item {
        FlatTreeRow::Dir {
            key,
            name,
            full_path,
            depth,
            count,
            expanded,
        } => {
            let pad_left = 10.0 + (*depth as f32) * 14.0;
            let path_toggle = full_path.clone();
            let chevron = if *expanded {
                icons::chevron_down(15.0, t.fg_tertiary)
            } else {
                icons::chevron_right(15.0, t.fg_tertiary)
            };

            row()
                .key(key.as_str())
                .role("button")
                .label(format!("Folder {name}"))
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .h(36.0)
                .pl(pad_left)
                .pr(10.0)
                .gap(6.0)
                .items_center()
                .radius(10.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.layer_2)
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    toggle_dir(st, &path_toggle);
                })
                .child(chevron)
                .child(
                    text(name.clone())
                        .font(text_sm(weight::MEDIUM))
                        .color(t.foreground)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(count.to_string())
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
        }
        FlatTreeRow::Doc {
            key,
            id,
            label,
            depth,
            meta,
        } => {
            let is_active = active == Some(id.as_str());
            let pad_left = 10.0 + (*depth as f32) * 14.0 + 22.0;
            let id_press = id.clone();
            let host_press = host.clone();

            let mut badge_row = row().w_full().min_w(0.0).items_center().gap(4.0);
            if let Some(sb) = status_badge_tok(t, meta) {
                badge_row = badge_row.child(sb);
            }
            badge_row = badge_row.child(type_badge_tok(t, &meta.r#type));

            col()
                .key(key.as_str())
                .role("button")
                .label(label.clone())
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .w_full()
                .min_w(0.0)
                .pl(pad_left)
                .pr(10.0)
                .py(6.0)
                .gap(3.0)
                .radius(10.0)
                .fill(if is_active {
                    t.layer_3
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(if is_active { t.layer_3 } else { t.layer_2 })
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    open_doc(st, &id_press, &host_press, tx);
                })
                .child(
                    text(label.clone())
                        .w_full()
                        .min_w(0.0)
                        .font(text_sm(if is_active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        }))
                        .color(t.foreground)
                        .truncate(),
                )
                .child(badge_row)
        }
    }
}

/// Renders the Knowledge concept directory tree inside the left rail.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = *tok(cx);
    let dark = cx.system_dark();
    let k = &s.viewers.knowledge;

    if k.list_loading && !k.list_loaded && k.docs.is_empty() {
        return col()
            .key("knowledge/tree/loading")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(12.0)
            .gap(8.0)
            .child(skeleton_bar(cx, "knowledge/tree/sk-1", 190.0))
            .child(skeleton_bar(cx, "knowledge/tree/sk-2", 130.0))
            .child(skeleton_bar(cx, "knowledge/tree/sk-3", 170.0));
    }

    if let Some(ref err) = k.list_error
        && k.docs.is_empty()
    {
        return col()
            .key("knowledge/tree/error")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(12.0)
            .gap(8.0)
            .child(
                text(err.as_str())
                    .font(text_sm(weight::NORMAL))
                    .color(t.danger)
                    .wrap(),
            )
            .child(
                button(cx, "Retry", ButtonVariant::Outline, ButtonSize::Sm)
                    .key("knowledge/tree/retry")
                    .on_press(|st: &mut State, _tx: &mut Tx| fetch_list(st)),
            );
    }

    // Use cached flat rows built on RPC/toggle mutations; fall back to an inline flatten for
    // headless fixtures that populate `k.docs` directly without calling `rebuild_tree_rows`.
    let use_cached = k.tree_rows_version > 0;
    let fallback: Option<Arc<Vec<FlatTreeRow>>> = if use_cached {
        None
    } else {
        Some(Arc::new(flatten_tree(
            &k.docs,
            k.dreaming_only,
            &k.expanded_dirs,
            &k.collapsed_dirs,
            k.dirs_seeded,
        )))
    };

    let row_count = match fallback.as_ref() {
        Some(f) => f.len(),
        None => k.tree_rows.len(),
    };

    if row_count == 0 {
        let msg = if k.dreaming_only {
            "Nothing changed by dreaming"
        } else {
            "No documents yet"
        };
        return col()
            .key("knowledge/tree/empty")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(12.0)
            .child(
                text(msg)
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    }

    let v_ver = (
        k.tree_rows_version,
        row_count,
        k.selected_path.as_deref(),
        k.dreaming_only,
        dark,
    );

    let rows_el = if let Some(fb) = fallback {
        let fb_key = Arc::clone(&fb);
        let fb_row = Arc::clone(&fb);
        col()
            .key("knowledge/tree/rows")
            .w_full()
            .min_w(0.0)
            .gap(1.0)
            .growth(GrowthSpec::default())
            .virtual_rows::<State>(
                row_count,
                ESTIMATED_ROW_HEIGHT,
                move |_s: &State, i: usize| {
                    fb_key
                        .get(i)
                        .map(|r| Cow::Owned(r.key().to_owned()))
                        .unwrap_or_else(|| Cow::Owned(format!("knowledge/row/{i}")))
                },
                move |s: &State, i: usize| match fb_row.get(i) {
                    Some(r) => render_flat_row(
                        t,
                        r,
                        s.viewers.knowledge.selected_path.as_deref(),
                        &s.viewers.knowledge.active_host,
                    ),
                    None => el().h(ESTIMATED_ROW_HEIGHT),
                },
            )
            .virtual_rows_version(v_ver)
            .virtual_overscan(0.15, 0.15)
    } else {
        col()
            .key("knowledge/tree/rows")
            .w_full()
            .min_w(0.0)
            .gap(1.0)
            .growth(GrowthSpec::default())
            .virtual_rows::<State>(
                row_count,
                ESTIMATED_ROW_HEIGHT,
                |s: &State, i: usize| {
                    s.viewers
                        .knowledge
                        .tree_rows
                        .get(i)
                        .map(|r| Cow::Borrowed(r.key()))
                        .unwrap_or_else(|| Cow::Owned(format!("knowledge/row/{i}")))
                },
                move |s: &State, i: usize| match s.viewers.knowledge.tree_rows.get(i) {
                    Some(r) => render_flat_row(
                        t,
                        r,
                        s.viewers.knowledge.selected_path.as_deref(),
                        &s.viewers.knowledge.active_host,
                    ),
                    None => el().h(ESTIMATED_ROW_HEIGHT),
                },
            )
            .virtual_rows_version(v_ver)
            .virtual_overscan(0.15, 0.15)
    };

    col()
        .key("knowledge/tree/nav")
        .role("navigation")
        .label("Documents")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(6.0)
        .py(4.0)
        .scroll(ScrollSpec::default())
        .child(rows_el)
}

fn skeleton_bar(cx: &Cx<State>, key: &str, width: f32) -> El {
    let t = tok(cx);
    el().key(key)
        .w(width)
        .h(20.0)
        .radius(6.0)
        .fill(t.layer_2)
}
