//! Knowledge hierarchical directory tree sidebar (`Tree.tsx`).
//!
//! Renders collapsible folder nodes (with item counts) and document rows (with title, dreaming
//! `StatusBadge`, and outline `type` badge), plus loading skeletons, error retry, and empty state.
//!
//! Owned by lane `viewer-knowledge`.

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, text};

use crate::app::State;
use crate::icons;
use crate::library::router::ViewHost;
use crate::theme::{text_sm, text_xs, tok, weight};
use crate::ui::button::{ButtonSize, ButtonVariant, button};
use crate::wire::types::Meta;

use super::status::{changed_by_dreaming, status_badge, type_badge};
use super::{fetch_list, is_dir_expanded, open_doc, toggle_dir};

struct DirNode<'a> {
    name: String,
    full_path: String,
    dirs: Vec<DirNode<'a>>,
    docs: Vec<&'a Meta>,
    count: usize,
}

impl<'a> DirNode<'a> {
    fn new(name: String, full_path: String) -> Self {
        Self {
            name,
            full_path,
            dirs: Vec::new(),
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
        let segs: Vec<&str> = m.id.split('/').collect();
        root.count += 1;
        let mut cur = &mut root;
        if segs.len() > 1 {
            let mut acc = String::new();
            for &seg in &segs[..segs.len() - 1] {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(seg);
                let idx = match cur.dirs.iter().position(|d| d.name == seg) {
                    Some(i) => i,
                    None => {
                        cur.dirs.push(DirNode::new(seg.to_owned(), acc.clone()));
                        cur.dirs.len() - 1
                    }
                };
                cur = &mut cur.dirs[idx];
                cur.count += 1;
            }
        }
        cur.docs.push(m);
    }
    root
}

/// Renders the Knowledge concept directory tree inside the left rail.
///
/// Frozen seam: `pub fn view(s: &State, cx: &mut Cx<State>) -> El`.
pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let t = tok(cx);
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

    let metas: Vec<&Meta> = k
        .docs
        .iter()
        .map(|c| &c.meta)
        .filter(|m| !k.dreaming_only || changed_by_dreaming(m))
        .collect();
    let root = build_tree(metas);

    if root.count == 0 {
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

    let mut nav = col()
        .key("knowledge/tree/nav")
        .role("navigation")
        .label("Documents")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(6.0)
        .py(4.0)
        .gap(1.0)
        .scroll(ScrollSpec::default());

    let active = k.selected_path.as_deref();
    let host = k.active_host.clone();
    append_dir_body(s, cx, &root, 0, active, &host, &mut nav);
    nav
}

fn append_dir_body(
    s: &State,
    cx: &Cx<State>,
    dir: &DirNode<'_>,
    depth: usize,
    active: Option<&str>,
    host: &ViewHost,
    out: &mut El,
) {
    let t = tok(cx);
    let k = &s.viewers.knowledge;

    for child_dir in &dir.dirs {
        let expanded = is_dir_expanded(k, &child_dir.full_path);
        let pad_left = 10.0 + (depth as f32) * 14.0;
        let path_toggle = child_dir.full_path.clone();

        let chevron = if expanded {
            icons::chevron_down(15.0, t.fg_tertiary)
        } else {
            icons::chevron_right(15.0, t.fg_tertiary)
        };

        let trigger = row()
            .key(format!("knowledge/dir/{}", child_dir.full_path))
            .role("button")
            .label(format!("Folder {}", child_dir.name))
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
                text(child_dir.name.clone())
                    .font(text_sm(weight::MEDIUM))
                    .color(t.foreground)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                text(child_dir.count.to_string())
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );

        *out = std::mem::replace(out, col()).child(trigger);

        if expanded {
            append_dir_body(s, cx, child_dir, depth + 1, active, host, out);
        }
    }

    for meta in &dir.docs {
        let is_active = active == Some(meta.id.as_str());
        let pad_left = 10.0 + (depth as f32) * 14.0 + 22.0;
        let fallback_slug = meta
            .id
            .rsplit('/')
            .next()
            .unwrap_or(meta.id.as_str());
        let label_text = if meta.title.trim().is_empty() {
            fallback_slug.to_owned()
        } else {
            meta.title.clone()
        };

        let id_press = meta.id.clone();
        let host_press = host.clone();

        let mut badge_row = row().w_full().min_w(0.0).items_center().gap(4.0);
        if let Some(sb) = status_badge(cx, meta) {
            badge_row = badge_row.child(sb);
        }
        badge_row = badge_row.child(type_badge(cx, &meta.r#type));

        let doc_row = col()
            .key(format!("knowledge/doc/{}", meta.id))
            .role("button")
            .label(label_text.clone())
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
                text(label_text)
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
            .child(badge_row);

        *out = std::mem::replace(out, col()).child(doc_row);
    }
}

fn skeleton_bar(cx: &Cx<State>, key: &str, width: f32) -> El {
    let t = tok(cx);
    el().key(key)
        .w(width)
        .h(20.0)
        .radius(6.0)
        .fill(t.layer_2)
}
