//! Zip/tar archive artifact browser, member tree, filter, and entry inspector.
//!
//! Ports `crates/desktop/ui/src/components/artifacts/ArchiveView.tsx` in full, including:
//! - Hierarchical folder/file tree built from `/`-separated archive entry paths
//! - Folder size aggregation and folders-first alphabetical sorting
//! - Path substring filter input
//! - Collapsible directories (`ArchiveView`'s `closed` state)
//! - Truncation notice at 5,000 entries + container format / encrypted / manifest metadata
//! - Selected entry inspector bar (path, uncompressed & compressed sizes, Unix mode, mtime, Copy path)
//! - Download / Save as… button wired to `ExportArtifact`
//!
//! Owned by lane `viewer-artifacts`.

use std::collections::{BTreeMap, BTreeSet};

use rune::{Color, Cursor, Cx, El, TextEdit, Tx, col, el, row, text};

use crate::app::State;
use crate::composer_meta::money::fmt_bytes;
use crate::icons;
use crate::status::NoticeKind;
use crate::theme::{radius, sp, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    BadgeContent, BadgeProps, BadgeVariant, ButtonContent, ButtonProps, ButtonSize, ButtonVariant,
    InputProps, badge_with, button_with, input_with,
};
use crate::viewers::artifacts::{self, ArchiveListingState, format_unix_date, push_toast};
use crate::wire::types::{ArchiveEntry, ArchiveListing, Artifact};

/// Entry cap matching `ARCHIVE_ENTRY_CAP = 5000` in `ArchiveView.tsx`.
pub const ARCHIVE_ENTRY_CAP: u64 = 5_000;

/// Hierarchical node built from flat `ArchiveEntry` records (`buildTree` in `ArchiveView.tsx`).
#[derive(Clone, Debug, Default)]
pub struct ArchiveNode {
    pub name: String,
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub compressed: Option<u64>,
    pub mtime: Option<i64>,
    pub mode: Option<u32>,
    pub children: BTreeMap<String, ArchiveNode>,
}

/// Flattened visible row for rendering the archive tree cleanly without deeply nested layout trees.
#[derive(Clone, Debug)]
struct FlatArchiveRow {
    path: String,
    name: String,
    dir: bool,
    size: u64,
    mtime: Option<i64>,
    depth: usize,
    is_open: bool,
}

/// Build the nested directory/file tree from `entries`, summing folder sizes recursively.
///
/// Mirrors `buildTree(entries)` in `ArchiveView.tsx:28-59`.
/// Note: `entry.path` is display data only — never a filesystem path or link target.
pub fn build_tree(entries: &[ArchiveEntry]) -> ArchiveNode {
    let mut root = ArchiveNode {
        name: String::new(),
        path: String::new(),
        dir: true,
        size: 0,
        compressed: None,
        mtime: None,
        mode: None,
        children: BTreeMap::new(),
    };

    for entry in entries {
        let parts: Vec<&str> = entry.path.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let mut cur = &mut root;
        let mut prefix = String::new();
        for (i, part) in parts.iter().enumerate() {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            let last = i + 1 == parts.len();
            let node = cur
                .children
                .entry((*part).to_owned())
                .or_insert_with(|| ArchiveNode {
                    name: (*part).to_owned(),
                    path: prefix.clone(),
                    dir: !last || entry.is_dir,
                    size: 0,
                    compressed: None,
                    mtime: None,
                    mode: None,
                    children: BTreeMap::new(),
                });
            if last {
                if !entry.is_dir {
                    node.dir = false;
                    node.size = entry.size;
                    node.compressed = entry.compressed;
                }
                if entry.mtime.is_some() {
                    node.mtime = entry.mtime;
                }
                if entry.mode.is_some() {
                    node.mode = entry.mode;
                }
            }
            cur = node;
        }
    }

    sum_folder_sizes(&mut root);
    root
}

fn sum_folder_sizes(node: &mut ArchiveNode) -> u64 {
    if !node.dir {
        return node.size;
    }
    let mut total = 0u64;
    for child in node.children.values_mut() {
        total = total.saturating_add(sum_folder_sizes(child));
    }
    node.size = total;
    total
}

fn sorted_children(node: &ArchiveNode) -> Vec<&ArchiveNode> {
    let mut list: Vec<&ArchiveNode> = node.children.values().collect();
    list.sort_by(|a, b| {
        if a.dir != b.dir {
            return if a.dir {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Greater
            };
        }
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    list
}

fn flatten_tree(
    node: &ArchiveNode,
    depth: usize,
    closed: &BTreeSet<String>,
    out: &mut Vec<FlatArchiveRow>,
) {
    for child in sorted_children(node) {
        let is_open = !closed.contains(&child.path);
        out.push(FlatArchiveRow {
            path: child.path.clone(),
            name: child.name.clone(),
            dir: child.dir,
            size: child.size,
            mtime: child.mtime,
            depth,
            is_open,
        });
        if child.dir && is_open {
            flatten_tree(child, depth + 1, closed, out);
        }
    }
}

/// Format an optional Unix mode bitmask into `rwxr-xr-x (0755)`.
fn format_mode(mode: u32) -> String {
    let bits = mode & 0o7777;
    let mut perm = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let triad = (bits >> shift) & 0o7;
        perm.push(if triad & 4 != 0 { 'r' } else { '-' });
        perm.push(if triad & 2 != 0 { 'w' } else { '-' });
        perm.push(if triad & 1 != 0 { 'x' } else { '-' });
    }
    format!("{perm} ({bits:04o})")
}

fn icon_text_content(icon: El, label: &str, color: Color) -> ButtonContent {
    ButtonContent::Children(vec![
        icon,
        text(label)
            .font(text_xs(weight::MEDIUM))
            .color(color),
    ])
}

/// Frozen seam (`CONTRACT.md`): render the full archive browser for `call_id`.
pub fn view(s: &State, cx: &mut Cx<State>, call_id: &str) -> El {
    let t = tok(cx);
    let art = artifacts::find_artifact(s, call_id);
    let listing_state = s.viewers.artifacts.archive_listings.get(call_id);

    let Some(artifact) = art else {
        return col()
            .key(format!("archive:missing:{call_id}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .center()
            .padding(sp(6.0))
            .child(
                text("Archive metadata unavailable.")
                    .font(text_sm(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
    };

    match listing_state {
        None | Some(ArchiveListingState::Loading) => view_loading(cx, artifact),
        Some(ArchiveListingState::Error(msg)) => view_error(cx, artifact, msg),
        Some(ArchiveListingState::Loaded(listing)) => {
            view_loaded(s, cx, call_id, artifact, listing)
        }
    }
}

fn view_loading(cx: &Cx<State>, artifact: &Artifact) -> El {
    let t = tok(cx);
    col()
        .key(format!("archive:loading:{}", artifact.call_id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(sp(6.0))
        .py(sp(5.0))
        .gap(sp(3.0))
        .child(
            row()
                .items_center()
                .gap(sp(2.0))
                .child(icons::archive(16.0, t.fg_tertiary))
                .child(
                    text(format!("Reading {}…", artifact.name))
                        .font(text_sm(weight::MEDIUM))
                        .color(t.fg_secondary)
                        .truncate()
                        .min_w(0.0),
                ),
        )
        .child(
            col()
                .gap(sp(2.0))
                .max_w(640.0)
                .child(el().h(28.0).w_full().radius(radius::SM).fill(t.bg_layer_2))
                .child(
                    el().h(24.0)
                        .w_full()
                        .radius(radius::SM)
                        .fill(t.bg_layer_2.alpha(0.7)),
                )
                .child(
                    el().h(24.0)
                        .w(480.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2.alpha(0.5)),
                )
                .child(
                    el().h(24.0)
                        .w(520.0)
                        .radius(radius::SM)
                        .fill(t.bg_layer_2.alpha(0.4)),
                ),
        )
}

fn view_error(cx: &Cx<State>, artifact: &Artifact, err_detail: &str) -> El {
    let t = tok(cx);
    let art_download = artifact.clone();
    let call_retry = artifact.call_id.clone();

    col()
        .key(format!("archive:err:{}", artifact.call_id))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(sp(6.0))
        .py(sp(6.0))
        .gap(sp(3.0))
        .child(
            col()
                .max_w(520.0)
                .gap(sp(2.5))
                .padding(sp(4.0))
                .radius(radius::MD)
                .border(1.0, t.border_subtle)
                .fill(t.bg_layer_1)
                .child(
                    row()
                        .items_center()
                        .gap(sp(2.0))
                        .child(icons::file_archive(18.0, t.fg_secondary))
                        .child(
                            text(artifact.name.clone())
                                .font(text_sm(weight::SEMIBOLD))
                                .color(t.fg_primary)
                                .truncate()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                )
                .child(
                    text("No listing: the archive could not be read when it was shown. It can still be downloaded.")
                        .font(text_sm(weight::NORMAL))
                        .color(t.fg_secondary)
                        .wrap(),
                )
                .child(if !err_detail.is_empty() {
                    text(err_detail.to_owned())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .wrap()
                } else {
                    el()
                })
                .child(
                    row()
                        .items_center()
                        .gap(sp(2.0))
                        .mt(sp(1.0))
                        .child(
                            button_with(
                                cx,
                                icon_text_content(
                                    icons::download(14.0, t.fg_primary),
                                    "Save as…",
                                    t.fg_primary,
                                ),
                                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                                    .key(format!("archive:err-dl:{}", artifact.call_id)),
                            )
                            .press_on_return()
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                artifacts::export_artifact(s, &art_download, tx);
                            }),
                        )
                        .child(
                            button_with(
                                cx,
                                icon_text_content(
                                    icons::refresh_cw(14.0, t.fg_secondary),
                                    "Retry listing",
                                    t.fg_secondary,
                                ),
                                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                                    .key(format!("archive:err-retry:{}", artifact.call_id)),
                            )
                            .press_on_return()
                            .on_press(move |s: &mut State, _tx: &mut Tx| {
                                s.viewers.artifacts.archive_listings.remove(&call_retry);
                                artifacts::ensure_archive_listing_loaded(s, &call_retry);
                            }),
                        ),
                ),
        )
}

fn view_loaded(
    s: &State,
    cx: &mut Cx<State>,
    call_id: &str,
    artifact: &Artifact,
    listing: &ArchiveListing,
) -> El {
    let t = tok(cx);
    let st = &s.viewers.artifacts;
    let needle = st.archive_filter_edit.text.trim().to_lowercase();

    let filtered: Vec<ArchiveEntry> = if needle.is_empty() {
        listing.entries.clone()
    } else {
        listing
            .entries
            .iter()
            .filter(|e| e.path.to_lowercase().contains(&needle))
            .cloned()
            .collect()
    };

    let tree = build_tree(&filtered);
    let mut flat_rows = Vec::with_capacity(filtered.len());
    flatten_tree(&tree, 0, &st.archive_closed_dirs, &mut flat_rows);

    let selected_entry = st.selected_archive_entry.as_deref().and_then(|sel| {
        listing
            .entries
            .iter()
            .find(|e| e.path.trim_end_matches('/') == sel.trim_end_matches('/'))
    });

    // Summary line matching `ArchiveView.tsx:101-106`.
    let entry_word = if listing.total_entries == 1 {
        "entry"
    } else {
        "entries"
    };
    let summary_text = format!(
        "{} {entry_word} · {} unpacked · {} archive",
        format_count(listing.total_entries),
        fmt_bytes(listing.total_size),
        fmt_bytes(artifact.bytes),
    );

    let art_download = artifact.clone();
    let header_bar = row()
        .key(format!("archive:hdr:{call_id}"))
        .w_full()
        .items_center()
        .justify_between()
        .gap(sp(3.0))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .items_center()
                        .gap(sp(1.5))
                        .min_w(0.0)
                        .child(icons::file_archive(15.0, t.fg_secondary))
                        .child(
                            text(artifact.name.clone())
                                .font(text_sm(weight::MEDIUM))
                                .color(t.fg_primary)
                                .truncate()
                                .min_w(0.0),
                        )
                        .child(if let Some(fmt) = listing.format.as_deref() {
                            badge_with(
                                cx,
                                BadgeContent::Text(fmt.to_uppercase()),
                                BadgeProps::new(BadgeVariant::Secondary)
                                    .key(format!("archive:fmt:{call_id}")),
                            )
                        } else {
                            el()
                        })
                        .child(if listing.encrypted > 0 {
                            badge_with(
                                cx,
                                BadgeContent::Text(format!("{} encrypted", listing.encrypted)),
                                BadgeProps::new(BadgeVariant::Outline)
                                    .key(format!("archive:enc:{call_id}")),
                            )
                        } else {
                            el()
                        }),
                )
                .child(
                    row()
                        .items_center()
                        .gap(sp(1.5))
                        .flex_wrap()
                        .child(
                            text(summary_text)
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_tertiary),
                        )
                        .child(if listing.truncated {
                            text(format!(
                                "· listing truncated at {}",
                                format_count(ARCHIVE_ENTRY_CAP)
                            ))
                            .font(text_xs(weight::MEDIUM))
                            .color(t.status_warning_fg)
                        } else {
                            el()
                        }),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(sp(1.5))
                .shrink_by(0.0)
                .child(if !st.archive_closed_dirs.is_empty() {
                    button_with(
                        cx,
                        ButtonContent::Text("Expand all".into()),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                            .key(format!("archive:expand-all:{call_id}")),
                    )
                    .press_on_return()
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.artifacts.archive_closed_dirs.clear();
                    })
                } else {
                    el()
                })
                .child(
                    button_with(
                        cx,
                        icon_text_content(
                            icons::download(14.0, t.fg_primary),
                            "Save as…",
                            t.fg_primary,
                        ),
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                            .key(format!("archive:download:{call_id}")),
                    )
                    .press_on_return()
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        artifacts::export_artifact(s, &art_download, tx);
                    }),
                ),
        );

    // Filter input bar (`ArchiveView.tsx:113-118`).
    let has_filter = !needle.is_empty();
    let filter_bar = row()
        .key(format!("archive:filter-row:{call_id}"))
        .w_full()
        .items_center()
        .gap(sp(2.0))
        .child(
            el().grow(1.0).min_w(0.0).child(
                input_with(
                    cx,
                    format!("archive:filter:{call_id}"),
                    &st.archive_filter_edit,
                    InputProps::default()
                        .placeholder("Filter paths…")
                        .a11y_label("Filter archive paths"),
                )
                .h(32.0)
                .on_edit(|s: &mut State| &mut s.viewers.artifacts.archive_filter_edit),
            ),
        )
        .child(if has_filter {
            row()
                .items_center()
                .gap(sp(1.5))
                .shrink_by(0.0)
                .child(
                    text(format!("{} of {}", filtered.len(), listing.entries.len()))
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                )
                .child(
                    button_with(
                        cx,
                        ButtonContent::El(icons::x(13.0, t.fg_secondary)),
                        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .key(format!("archive:filter-clear:{call_id}"))
                            .a11y_label("Clear filter"),
                    )
                    .press_on_return()
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.viewers.artifacts.archive_filter_edit = TextEdit::default();
                    }),
                )
        } else {
            el()
        });

    // Optional manifest callout when the archive carries a recognised manifest member.
    let manifest_banner = listing.manifest.as_ref().map(|mf| {
        row()
            .key(format!("archive:manifest:{call_id}"))
            .w_full()
            .items_center()
            .gap(sp(2.0))
            .px(sp(3.0))
            .py(sp(1.5))
            .radius(radius::SM)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1)
            .child(icons::info(13.0, t.fg_tertiary))
            .child(
                text(format!("Package manifest: {mf}"))
                    .font(text_xs_mono(weight::NORMAL))
                    .color(t.fg_secondary)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            )
    });

    // Tree body inside bordered rounded container (`ArchiveView.tsx:120-128`).
    let tree_body = if flat_rows.is_empty() {
        col()
            .key(format!("archive:empty:{call_id}"))
            .w_full()
            .grow(1.0)
            .min_h(120.0)
            .center()
            .padding(sp(6.0))
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1)
            .child(
                text(if has_filter {
                    "No matching paths."
                } else {
                    "Empty archive."
                })
                .font(text_sm(weight::NORMAL))
                .color(t.fg_tertiary),
            )
    } else {
        let selected_path = st.selected_archive_entry.clone();
        let rows_count = flat_rows.len();
        let call_key = call_id.to_owned();
        let rows_data = flat_rows;

        let list_el = col()
            .key(format!("archive:tree-scroll:{call_id}"))
            .w_full()
            .min_w(0.0)
            .grow(1.0)
            .min_h(0.0)
            .scroll(rune::ScrollSpec::default())
            .child(
                col()
                    .key(format!("archive:tree-vrows:{call_id}"))
                    .w_full()
                    .min_w(0.0)
                    .growth(rune::GrowthSpec::default())
                    .virtual_rows::<State>(
                        rows_count,
                        28.0,
                        {
                            let rows_k = rows_data.clone();
                            let ck = call_key.clone();
                            move |_s: &State, i: usize| {
                                let r = &rows_k[i];
                                std::borrow::Cow::Owned(format!("ar:{ck}:{}:{i}", r.path))
                            }
                        },
                        {
                            let rows_r = rows_data;
                            let ck = call_key;
                            move |_s: &State, i: usize| {
                                let r = &rows_r[i];
                                render_tree_row(
                                    t,
                                    &ck,
                                    r,
                                    selected_path.as_deref() == Some(r.path.as_str()),
                                )
                            }
                        },
                    )
                    .virtual_rows_version(
                        (rows_count as u64)
                            ^ ((st.archive_closed_dirs.len() as u64) << 20)
                            ^ (st
                                .selected_archive_entry
                                .as_deref()
                                .map(artifacts::hash_str)
                                .unwrap_or(0)),
                    )
                    .virtual_overscan(0.2, 0.2),
            );

        col()
            .key(format!("archive:tree-box:{call_id}"))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1)
            .clip_rounded(radius::MD)
            .child(
                row()
                    .w_full()
                    .h(26.0)
                    .items_center()
                    .px(sp(2.5))
                    .gap(sp(2.0))
                    .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
                    .fill(t.bg_layer_2.alpha(0.45))
                    .child(
                        text("Path")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary)
                            .grow(1.0)
                            .min_w(0.0),
                    )
                    .child(
                        text("Size")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary)
                            .w(76.0),
                    )
                    .child(
                        text("Modified")
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(t.fg_tertiary)
                            .w(92.0),
                    ),
            )
            .child(list_el)
    };

    // Selected entry detail bar at the bottom when a member is selected.
    let detail_footer = selected_entry.map(|entry| {
        let path_copy = entry.path.clone();
        let art_dl = artifact.clone();
        let size_detail = match entry.compressed {
            Some(comp) if comp > 0 && entry.size > 0 => {
                let ratio = (comp as f64 / entry.size as f64) * 100.0;
                format!(
                    "{} ({} stored · {ratio:.0}%)",
                    fmt_bytes(entry.size),
                    fmt_bytes(comp)
                )
            }
            _ => fmt_bytes(entry.size),
        };
        let mut meta_parts = vec![size_detail];
        if let Some(m) = entry.mode {
            meta_parts.push(format_mode(m));
        }
        if let Some(ts) = entry.mtime {
            meta_parts.push(format_unix_date(ts));
        }

        row()
            .key(format!("archive:sel-bar:{call_id}"))
            .w_full()
            .items_center()
            .justify_between()
            .gap(sp(3.0))
            .px(sp(3.0))
            .py(sp(2.0))
            .radius(radius::MD)
            .border(1.0, t.border_subtle)
            .fill(t.bg_layer_1)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(entry.path.clone())
                            .font(text_xs_mono(weight::MEDIUM))
                            .color(t.fg_primary)
                            .truncate()
                            .min_w(0.0),
                    )
                    .child(
                        text(meta_parts.join(" · "))
                            .font(text_xs(weight::NORMAL))
                            .color(t.fg_tertiary)
                            .truncate()
                            .min_w(0.0),
                    ),
            )
            .child(
                row()
                    .items_center()
                    .gap(sp(1.5))
                    .shrink_by(0.0)
                    .child(
                        button_with(
                            cx,
                            icon_text_content(
                                icons::copy(13.0, t.fg_secondary),
                                "Copy path",
                                t.fg_secondary,
                            ),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                                .key(format!("archive:sel-copy:{call_id}")),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            tx.copy(path_copy.clone());
                            push_toast(s, NoticeKind::Info, "Entry path copied");
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            icon_text_content(
                                icons::download(13.0, t.fg_primary),
                                "Save archive…",
                                t.fg_primary,
                            ),
                            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                                .key(format!("archive:sel-dl:{call_id}")),
                        )
                        .press_on_return()
                        .on_press(move |s: &mut State, tx: &mut Tx| {
                            artifacts::export_artifact(s, &art_dl, tx);
                        }),
                    )
                    .child(
                        button_with(
                            cx,
                            ButtonContent::El(icons::x(13.0, t.fg_tertiary)),
                            ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                                .key(format!("archive:sel-close:{call_id}"))
                                .a11y_label("Clear selection"),
                        )
                        .press_on_return()
                        .on_press(|s: &mut State, _tx: &mut Tx| {
                            s.viewers.artifacts.selected_archive_entry = None;
                        }),
                    ),
            )
    });

    let mut root_col = col()
        .key(format!("archive:root:{call_id}"))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(sp(6.0))
        .py(sp(5.0))
        .gap(sp(3.0))
        .child(header_bar)
        .child(filter_bar);

    if let Some(mf) = manifest_banner {
        root_col = root_col.child(mf);
    }
    root_col = root_col.child(tree_body);
    if let Some(footer) = detail_footer {
        root_col = root_col.child(footer);
    }
    root_col
}

fn render_tree_row(
    t: &'static crate::theme::Tok,
    call_id: &str,
    r: &FlatArchiveRow,
    selected: bool,
) -> El {
    let indent = 8.0 + (r.depth as f32) * 16.0;
    let display_name = if r.dir {
        format!("{}/", r.name)
    } else {
        r.name.clone()
    };
    let date_label = r.mtime.map(format_unix_date).unwrap_or_default();

    let lead_chevron = if r.dir {
        el().w(14.0)
            .h(14.0)
            .center()
            .shrink_by(0.0)
            .child(if r.is_open {
                icons::chevron_down(12.0, t.fg_tertiary)
            } else {
                icons::chevron_right(12.0, t.fg_tertiary)
            })
    } else {
        el().w(14.0).h(14.0).shrink_by(0.0)
    };

    let kind_glyph = el().shrink_by(0.0).child(if r.dir {
        icons::folder(14.0, t.fg_tertiary)
    } else {
        icons::file(14.0, t.fg_tertiary)
    });

    let path_toggle = r.path.clone();
    let is_dir = r.dir;

    row()
        .key(format!("ar:row:{call_id}:{}", r.path))
        .w_full()
        .h(28.0)
        .items_center()
        .pl(indent)
        .pr(sp(2.5))
        .gap(sp(1.5))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .fill(if selected {
            t.bg_layer_2
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.bg_layer_2)
        .child(lead_chevron)
        .child(kind_glyph)
        .child(
            text(display_name)
                .font(text_xs_mono(if r.dir {
                    weight::MEDIUM
                } else {
                    weight::NORMAL
                }))
                .color(t.fg_primary)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            text(fmt_bytes(r.size))
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .w(76.0)
                .shrink_by(0.0),
        )
        .child(
            text(date_label)
                .font(text_xs_mono(weight::NORMAL))
                .color(t.fg_tertiary)
                .w(92.0)
                .shrink_by(0.0),
        )
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if is_dir {
                if !s.viewers.artifacts.archive_closed_dirs.remove(&path_toggle) {
                    s.viewers
                        .artifacts
                        .archive_closed_dirs
                        .insert(path_toggle.clone());
                }
            } else {
                s.viewers.artifacts.selected_archive_entry = Some(path_toggle.clone());
            }
        })
}

fn format_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}
