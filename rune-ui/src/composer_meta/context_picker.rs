//! Port of `crates/desktop/ui/src/components/chat/ContextPicker.tsx`.
//!
//! Modal dialog for inspecting and selectively removing items from a session's active context:
//! fetches `context_items`, renders the two-section category/group/item picker with tri-state
//! checkboxes, paginated groups (`FIRST = 4`, `PAGE = 100`), token bars, review step with
//! protocol-companion expansion and warning callouts, and sends a single guarded `remove_context`.

use std::collections::BTreeSet;
use std::f32::consts::FRAC_PI_2;

use rune::{
    Color, Cursor, Cx, El, GridTrack, Key, KeyEvent, LiveRegion, ScrollSpec, Span, TextStyle, Tx,
    col, el, rich, row, text,
};

use crate::app::State;
use crate::icons;
use crate::rpc::ConnState;
use crate::theme::{Tok, tok};
use crate::ui::{self, ButtonSize, ButtonVariant};
use crate::wire::methods;
use crate::wire::types::{AgentContextTarget, ContextItem, ContextKind};

use super::shake::{
    Category, Group, Section, ShakeWord, Tri, approx, catalog, expand, preselect, review,
    selected_tokens, target_key, to_input_target, toggle, tri, word_kinds,
};
use super::ContextPickerPhase;

/// Shown when the session is running or its context is stale (`ContextPicker.tsx` line 46).
pub const BUSY: &str = "Session is busy; wait or stop it, then retry.";

/// Items shown per group before "Show N more"; each press shows up to `PAGE` more.
const FIRST: usize = 4;
const PAGE: usize = 100;

/// Open the shared Shake Context picker (`openContextPicker` in `ContextPicker.tsx`):
/// - `targets`: preselects exact server-issued targets and jumps straight to Review.
/// - `word`: preselects that category's items and expands its category row.
/// - bare (`None`, `None`): opens the full inventory unselected.
pub fn open_context_picker(
    s: &mut State,
    session: String,
    word: Option<ShakeWord>,
    targets: Option<Vec<AgentContextTarget>>,
    expected_revision: Option<String>,
) {
    if s.conn != ConnState::Open {
        s.meta.last_notice = Some("Not connected".to_owned());
        return;
    }

    s.meta.context_picker.request_seq = s.meta.context_picker.request_seq.wrapping_add(1);
    let seq = s.meta.context_picker.request_seq;
    s.meta.context_picker.session = Some(session.clone());
    s.meta.context_picker.word = word;
    s.meta.context_picker.targets = targets.clone();
    s.meta.context_picker.expected_revision = expected_revision.clone();
    s.meta.context_picker.phase = ContextPickerPhase::Loading;
    s.meta.context_picker.open_categories.clear();
    s.meta.context_picker.shown_per_group.clear();

    load_inventory(s, session, seq, word, targets, expected_revision);
}

fn load_inventory(
    s: &mut State,
    session: String,
    seq: u64,
    word: Option<ShakeWord>,
    targets: Option<Vec<AgentContextTarget>>,
    expected_revision: Option<String>,
) {
    s.rpc
        .call::<methods::ContextItems>((session,), move |s, res, tx| {
            if s.meta.context_picker.request_seq != seq {
                return;
            }
            match res {
                Err(err) => {
                    s.meta.context_picker.phase = ContextPickerPhase::Error {
                        message: err.to_string(),
                        retry: true,
                    };
                }
                Ok(snap) => {
                    if !snap.editable {
                        let msg = snap
                            .reason
                            .clone()
                            .unwrap_or_else(|| BUSY.to_owned());
                        s.meta.context_picker.phase = ContextPickerPhase::Error {
                            message: msg,
                            retry: true,
                        };
                        tx.instant();
                        return;
                    }
                    if let Some(exp) = expected_revision.as_deref() {
                        if exp != snap.revision {
                            s.meta.context_picker.phase = ContextPickerPhase::Error {
                                message: "The context changed since this was shown. Reload the transcript and review again.".to_owned(),
                                retry: false,
                            };
                            tx.instant();
                            return;
                        }
                    }

                    let all: BTreeSet<String> = snap
                        .items
                        .iter()
                        .map(|i| target_key(&i.target))
                        .collect();

                    if let Some(req_targets) = targets.as_deref() {
                        let selected: BTreeSet<String> = req_targets
                            .iter()
                            .map(target_key)
                            .filter(|k| all.contains(k))
                            .collect();
                        if selected.is_empty() {
                            s.meta.context_picker.phase = ContextPickerPhase::Error {
                                message: "That item is no longer in the current context.".to_owned(),
                                retry: false,
                            };
                            tx.instant();
                            return;
                        }
                        s.meta.context_picker.phase =
                            ContextPickerPhase::Review { snap, selected };
                        tx.instant();
                        return;
                    }

                    let selected = word
                        .map(|w| preselect(w, &snap.items))
                        .unwrap_or_default();
                    if let Some(w) = word {
                        if w != ShakeWord::Messages && selected.is_empty() {
                            s.meta.context_picker.phase = ContextPickerPhase::Error {
                                message: w.empty_message().to_owned(),
                                retry: false,
                            };
                            tx.instant();
                            return;
                        }
                        s.meta.context_picker.open_categories = word_kinds(w)
                            .iter()
                            .map(|&k| k.to_owned())
                            .collect();
                    }
                    s.meta.context_picker.phase = ContextPickerPhase::Pick { snap, selected };
                }
            }
            tx.instant();
        });
}

fn retry_inventory(s: &mut State) {
    let Some(session) = s.meta.context_picker.session.clone() else {
        return;
    };
    let word = s.meta.context_picker.word;
    let targets = s.meta.context_picker.targets.clone();
    let expected_revision = s.meta.context_picker.expected_revision.clone();
    s.meta.context_picker.request_seq = s.meta.context_picker.request_seq.wrapping_add(1);
    let seq = s.meta.context_picker.request_seq;
    s.meta.context_picker.phase = ContextPickerPhase::Loading;
    load_inventory(s, session, seq, word, targets, expected_revision);
}

fn confirm_removal(s: &mut State) {
    let Some(session) = s.meta.context_picker.session.clone() else {
        return;
    };
    let (snap, selected) = match &s.meta.context_picker.phase {
        ContextPickerPhase::Review { snap, selected } => (snap.clone(), selected.clone()),
        _ => return,
    };

    if s.conn != ConnState::Open {
        s.meta.context_picker.phase = ContextPickerPhase::Error {
            message: "Not connected. Review again once reconnected.".to_owned(),
            retry: true,
        };
        return;
    }

    if let Some(sm) = s.meta.sessions.get(&session) {
        if sm.running || sm.context_stale {
            s.meta.context_picker.phase = ContextPickerPhase::Error {
                message: BUSY.to_owned(),
                retry: true,
            };
            return;
        }
        if let Some(rev) = sm.context_revision.as_deref() {
            if rev != snap.revision {
                s.meta.context_picker.phase = ContextPickerPhase::Error {
                    message: "The context changed while you were reviewing. Review again."
                        .to_owned(),
                    retry: true,
                };
                return;
            }
        }
    }

    let (targets, _) = expand(&snap.items, &selected);
    let input_targets: Vec<_> = targets.iter().map(to_input_target).collect();
    let revision = snap.revision.clone();
    s.meta.context_picker.phase = ContextPickerPhase::Pending { snap, selected };

    s.rpc
        .call::<methods::RemoveContext>((session, revision, input_targets), |s, res, tx| {
            match res {
                Ok(r) => {
                    let mut parts: Vec<String> = Vec::new();
                    if r.messages > 0 {
                        parts.push(format!(
                            "{} message{}",
                            r.messages,
                            if r.messages == 1 { "" } else { "s" }
                        ));
                    }
                    if r.images > 0 {
                        parts.push(format!(
                            "{} image{}",
                            r.images,
                            if r.images == 1 { "" } else { "s" }
                        ));
                    }
                    if r.documents > 0 {
                        parts.push(format!(
                            "{} document{}",
                            r.documents,
                            if r.documents == 1 { "" } else { "s" }
                        ));
                    }
                    if r.surfaces > 0 {
                        parts.push(format!(
                            "{} surface{}",
                            r.surfaces,
                            if r.surfaces == 1 { "" } else { "s" }
                        ));
                    }
                    if r.heads > 0 {
                        parts.push(format!(
                            "{} summar{}",
                            r.heads,
                            if r.heads == 1 { "y" } else { "ies" }
                        ));
                    }
                    let notice = if parts.is_empty() {
                        "Nothing changed".to_owned()
                    } else {
                        format!(
                            "Removed from context: {} · ~{} tokens now",
                            parts.join(", "),
                            r.estimated_tokens
                        )
                    };
                    s.meta.last_notice = Some(notice);
                    s.meta.context_picker.phase = ContextPickerPhase::Closed;
                    s.meta.context_picker.session = None;
                    s.meta.context_picker.word = None;
                    s.meta.context_picker.targets = None;
                    s.meta.context_picker.expected_revision = None;
                    s.meta.context_picker.open_categories.clear();
                    s.meta.context_picker.shown_per_group.clear();
                }
                Err(err) => {
                    let msg = err.to_string();
                    let unknown = s.conn != ConnState::Open || msg.contains("-32300");
                    s.meta.context_picker.phase = ContextPickerPhase::Error {
                        message: if unknown {
                            format!(
                                "Connection lost; whether the removal committed is unknown. Review again before retrying. ({msg})"
                            )
                        } else {
                            format!("Nothing was changed: {msg}")
                        },
                        retry: true,
                    };
                }
            }
            tx.instant();
        });
}

/// Extract `HH:MM` from an RFC 3339 timestamp string (e.g. `2026-04-12T14:23:05Z` -> `14:23`).
fn clock(at: Option<&str>) -> Option<&str> {
    let s = at?;
    let t_pos = s.find('T').or_else(|| s.find(' '))?;
    let time = &s[t_pos + 1..];
    if time.len() >= 5
        && time.as_bytes()[0].is_ascii_digit()
        && time.as_bytes()[1].is_ascii_digit()
        && time.as_bytes()[2] == b':'
        && time.as_bytes()[3].is_ascii_digit()
        && time.as_bytes()[4].is_ascii_digit()
    {
        Some(&time[..5])
    } else {
        None
    }
}

/// Tri-state checkbox (`size-4` inside a 20×20 visual slot, `accent-foreground`).
fn checkbox(
    key: String,
    state: Tri,
    label: String,
    t: &Tok,
    on_toggle: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let active = state != Tri::None;
    let mut box_el = row()
        .key(key)
        .role("checkbox")
        .label(label)
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(16.0, 16.0)
        .center()
        .radius(4.0)
        .fill(if active {
            t.foreground
        } else {
            Color::TRANSPARENT
        })
        .border(1.0, if active { t.foreground } else { t.border_default })
        .on_press(on_toggle);

    box_el = match state {
        Tri::None => box_el.checked(false),
        Tri::Some => box_el
            .checked_mixed()
            .child(icons::minus(12.0, t.background)),
        Tri::All => box_el
            .checked(true)
            .child(icons::check(12.0, t.background)),
    };

    row().w(20.0).h(20.0).center().child(box_el)
}

/// Format badge or kind icon (`Badge` in `ContextPicker.tsx` lines 279–285).
fn item_badge(item: &ContextItem, t: &Tok) -> El {
    match item.kind {
        ContextKind::Image | ContextKind::Document => {
            let tag = item
                .detail
                .as_deref()
                .and_then(|d| d.split(' ').next())
                .filter(|s| !s.is_empty())
                .unwrap_or(if matches!(item.kind, ContextKind::Image) {
                    "IMG"
                } else {
                    "DOC"
                });
            row().w(22.0).center().child(
                text(tag.to_owned())
                    .font(TextStyle::new(9.0, 400.0).mono().lh(12.0))
                    .color(t.fg_tertiary)
                    .truncate(),
            )
        }
        ContextKind::Surface | ContextKind::Tool => row()
            .w(22.0)
            .center()
            .child(icons::braces(14.0, t.fg_tertiary)),
        _ => row()
            .w(22.0)
            .center()
            .child(icons::pilcrow(14.0, t.fg_tertiary)),
    }
}

/// Selected/total count cell (`Count` in `ContextPicker.tsx` lines 413–416).
fn count_cell(keys: &[String], selected: &BTreeSet<String>, t: &Tok) -> El {
    let n = keys.iter().filter(|k| selected.contains(*k)).count();
    let label = if n > 0 {
        format!("{n}/{}", keys.len())
    } else {
        keys.len().to_string()
    };
    row().w(40.0).justify_end().child(
        text(label)
            .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
            .color(t.fg_secondary),
    )
}

/// Token bar scaled to `max` + `~tokens` (`Tokens` in `ContextPicker.tsx` lines 262–271).
fn tokens_cell(value: u64, max: u64, color: Color, t: &Tok) -> El {
    let pct = ((value as f32) / (max.max(1) as f32)).clamp(0.03, 1.0);
    row()
        .w(120.0)
        .items_center()
        .justify_end()
        .gap(8.0)
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .h(6.0)
                .radius(999.0)
                .clip_rounded(999.0)
                .fill(t.bg_layer_2)
                .child(el().w_frac(pct).h_full().radius(999.0).fill(color)),
        )
        .child(
            text(approx(value))
                .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                .color(t.fg_primary),
        )
}

fn pick_item_row(item: &ContextItem, selected: &BTreeSet<String>, t: &Tok) -> El {
    let k = target_key(&item.target);
    let is_selected = selected.contains(&k);
    let sub = match (item.detail.as_deref(), clock(item.at.as_deref())) {
        (Some(d), Some(c)) if !d.is_empty() => Some(format!("{d} · {c}")),
        (Some(d), None) if !d.is_empty() => Some(d.to_owned()),
        (_, Some(c)) => Some(c.to_owned()),
        _ => None,
    };

    let k_row = k.clone();
    let k_check = k.clone();
    let mut label_col = col().min_w(0.0).child(
        text(item.label.clone())
            .font(TextStyle::new(14.0, 400.0).lh(20.0))
            .color(t.fg_primary)
            .truncate()
            .w_full(),
    );
    if let Some(sub_text) = sub {
        label_col = label_col.child(
            text(sub_text)
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_tertiary)
                .truncate()
                .w_full(),
        );
    }

    el().key(format!("composer-meta/shake-item-{k}"))
        .grid_columns(&[
            GridTrack::fixed(20.0),
            GridTrack::fixed(22.0),
            GridTrack::fr(1.0),
            GridTrack::auto(),
        ])
        .items_center()
        .gap(10.0)
        .min_h(44.0)
        .pl(78.0)
        .pr(10.0)
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            if let ContextPickerPhase::Pick { selected, .. } = &mut s.meta.context_picker.phase {
                toggle(std::slice::from_ref(&k_row), selected);
            }
        })
        .child(checkbox(
            format!("composer-meta/shake-item-cb-{k}"),
            if is_selected { Tri::All } else { Tri::None },
            item.label.clone(),
            t,
            move |s: &mut State, _tx: &mut Tx| {
                if let ContextPickerPhase::Pick { selected, .. } = &mut s.meta.context_picker.phase
                {
                    toggle(std::slice::from_ref(&k_check), selected);
                }
            },
        ))
        .child(item_badge(item, t))
        .child(label_col)
        .child(
            text(approx(u64::from(item.tokens)))
                .font(TextStyle::new(12.0, 400.0).lh(16.0).features("'tnum' 1"))
                .color(t.fg_secondary),
        )
}

fn pick_group_rows(
    s: &State,
    c: &Category,
    g: &Group,
    selected: &BTreeSet<String>,
    t: &Tok,
) -> El {
    let limit = s
        .meta
        .context_picker
        .shown_per_group
        .get(&g.id)
        .copied()
        .unwrap_or(FIRST);
    let rest = g.items.len().saturating_sub(limit);
    let swatch = c.color.resolve(t);

    let mut group_col = col()
        .key(format!("composer-meta/shake-group-{}", g.id))
        .role("group")
        .label(g.name.clone())
        .w_full();

    if c.groups.len() > 1 {
        let keys_row = g.keys.clone();
        let keys_cb = g.keys.clone();
        let state = tri(&g.keys, selected);
        group_col = group_col.child(
            el().key(format!("composer-meta/shake-group-head-{}", g.id))
                .grid_columns(&[
                    GridTrack::fixed(20.0),
                    GridTrack::fr(1.0),
                    GridTrack::auto(),
                    GridTrack::auto(),
                    GridTrack::fixed(32.0),
                ])
                .items_center()
                .gap(10.0)
                .min_h(44.0)
                .pl(48.0)
                .pr(10.0)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if let ContextPickerPhase::Pick { selected, .. } =
                        &mut s.meta.context_picker.phase
                    {
                        toggle(&keys_row, selected);
                    }
                })
                .child(checkbox(
                    format!("composer-meta/shake-group-cb-{}", g.id),
                    state,
                    format!("Select all {}", g.name),
                    t,
                    move |s: &mut State, _tx: &mut Tx| {
                        if let ContextPickerPhase::Pick { selected, .. } =
                            &mut s.meta.context_picker.phase
                        {
                            toggle(&keys_cb, selected);
                        }
                    },
                ))
                .child(
                    text(g.name.clone())
                        .font(TextStyle::new(14.0, 500.0).lh(20.0))
                        .color(t.fg_primary)
                        .truncate(),
                )
                .child(count_cell(&g.keys, selected, t))
                .child(tokens_cell(g.tokens, c.tokens, swatch, t))
                .child(el().w(32.0)),
        );
    }

    for item in g.items.iter().take(limit) {
        group_col = group_col.child(pick_item_row(item, selected, t));
    }

    if rest > 0 {
        let more_count = rest.min(PAGE);
        let gid = g.id.clone();
        let next_limit = limit + PAGE;
        group_col = group_col.child(
            row().w_full().py(4.0).pl(108.0).child(
                row()
                    .key(format!("composer-meta/shake-more-{}", g.id))
                    .role("button")
                    .focusable(true)
                    .press_on_return()
                    .cursor(Cursor::Pointer)
                    .min_h(44.0)
                    .items_center()
                    .on_press(move |s: &mut State, _tx: &mut Tx| {
                        s.meta
                            .context_picker
                            .shown_per_group
                            .insert(gid.clone(), next_limit);
                    })
                    .child(
                        text(format!("Show {more_count} more"))
                            .font(TextStyle::new(12.0, 400.0).lh(16.0))
                            .color(t.fg_accent),
                    ),
            ),
        );
    }

    group_col
}

fn pick_body(s: &State, cats: &[Category], selected: &BTreeSet<String>, t: &Tok) -> El {
    let max_tokens = cats.iter().map(|c| c.tokens).max().unwrap_or(1).max(1);

    let build_section = |sec: Section, title: &'static str, aside: Option<&'static str>| -> Option<El> {
        let list: Vec<&Category> = cats.iter().filter(|c| c.section == sec).collect();
        if list.is_empty() {
            return None;
        }
        let heading_style = TextStyle::new(11.0, 400.0).lh(16.0).tracking(0.55);
        let mut head = row()
            .w_full()
            .justify_between()
            .px(16.0)
            .pt(12.0)
            .pb(4.0)
            .child(
                text(title.to_ascii_uppercase())
                    .font(heading_style)
                    .color(t.fg_tertiary),
            );
        if let Some(right) = aside {
            head = head.child(
                text(right.to_ascii_uppercase())
                    .font(heading_style)
                    .color(t.fg_tertiary),
            );
        }

        let mut sec_col = col().w_full().label(title).child(head);
        for c in list {
            let is_open = s.meta.context_picker.open_categories.contains(c.kind_key);
            let swatch = c.color.resolve(t);
            let kind_row = c.kind_key;
            let kind_btn = c.kind_key;

            let lead = if c.section == Section::Output {
                let keys_cb = c.keys.clone();
                checkbox(
                    format!("composer-meta/shake-cat-cb-{}", c.kind_key),
                    tri(&c.keys, selected),
                    format!("Select all {}", c.name),
                    t,
                    move |s: &mut State, _tx: &mut Tx| {
                        if let ContextPickerPhase::Pick { selected, .. } =
                            &mut s.meta.context_picker.phase
                        {
                            toggle(&keys_cb, selected);
                        }
                    },
                )
            } else {
                el().w(20.0)
            };

            let mut name_col = col().min_w(0.0).child(
                text(c.name)
                    .font(TextStyle::new(14.0, 500.0).lh(20.0))
                    .color(t.fg_primary)
                    .truncate()
                    .w_full(),
            );
            if c.groups.len() > 1 {
                let breakdown: String = c
                    .groups
                    .iter()
                    .map(|g| format!("{} {}", g.items.len(), g.noun))
                    .collect::<Vec<_>>()
                    .join(" · ");
                name_col = name_col.child(
                    text(breakdown)
                        .font(TextStyle::new(12.0, 400.0).lh(16.0))
                        .color(t.fg_tertiary)
                        .truncate()
                        .w_full(),
                );
            }

            let chevron = icons::chevron_right(16.0, t.fg_secondary).rotate(if is_open {
                FRAC_PI_2
            } else {
                0.0
            });
            let expand_btn = row()
                .key(format!("composer-meta/shake-cat-toggle-{}", c.kind_key))
                .role("button")
                .label(format!("Show {}", c.name))
                .expanded(is_open)
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .size(32.0, 32.0)
                .center()
                .radius(t.radius - 2.0)
                .hover_fill(t.accent)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if !s.meta.context_picker.open_categories.remove(kind_btn) {
                        s.meta
                            .context_picker
                            .open_categories
                            .insert(kind_btn.to_owned());
                    }
                })
                .child(chevron);

            let cat_row = el()
                .key(format!("composer-meta/shake-cat-{}", c.kind_key))
                .grid_columns(&[
                    GridTrack::fixed(20.0),
                    GridTrack::fixed(10.0),
                    GridTrack::fr(1.0),
                    GridTrack::auto(),
                    GridTrack::auto(),
                    GridTrack::fixed(32.0),
                ])
                .items_center()
                .gap(10.0)
                .min_h(44.0)
                .pl(16.0)
                .pr(10.0)
                .cursor(Cursor::Pointer)
                .hover_fill(t.bg_layer_2)
                .on_press(move |s: &mut State, _tx: &mut Tx| {
                    if !s.meta.context_picker.open_categories.remove(kind_row) {
                        s.meta
                            .context_picker
                            .open_categories
                            .insert(kind_row.to_owned());
                    }
                })
                .child(lead)
                .child(el().size(10.0, 10.0).radius(3.0).fill(swatch))
                .child(name_col)
                .child(count_cell(&c.keys, selected, t))
                .child(tokens_cell(c.tokens, max_tokens, swatch, t))
                .child(expand_btn);

            let mut cat_block = col().w_full().child(cat_row);
            if is_open {
                for g in &c.groups {
                    cat_block = cat_block.child(pick_group_rows(s, c, g, selected, t));
                }
            }
            sec_col = sec_col.child(cat_block);
        }
        Some(sec_col)
    };

    let mut scroll = col()
        .key("composer-meta/shake-pick-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .pb(8.0);
    if let Some(out) = build_section(Section::Output, "Attachments & output", None) {
        scroll = scroll.child(out);
    }
    if let Some(conv) = build_section(
        Section::Conversation,
        "Conversation",
        Some("pick items · no select-all"),
    ) {
        scroll = scroll.child(conv);
    }
    scroll
}

fn warning_note(title: &str, body: &str, t: &Tok) -> El {
    let full = format!("{title} {body}");
    row()
        .mx(16.0)
        .mt(10.0)
        .px(12.0)
        .py(10.0)
        .radius(t.radius)
        .border(1.0, t.status_warning_border)
        .child(
            rich(full, vec![Span::new(0, title.len()).weight(600.0)])
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        )
}

fn review_body(
    cats: &[Category],
    items: &[ContextItem],
    selected: &BTreeSet<String>,
    t: &Tok,
) -> El {
    let r = review(cats, items, selected);
    let mut list = col()
        .w_full()
        .px(16.0)
        .pt(6.0)
        .role("list")
        .label("Will be removed");

    let last_idx = r.lines.len().saturating_sub(1);
    for (idx, line) in r.lines.iter().enumerate() {
        let mut row_el = row()
            .key(format!("composer-meta/shake-review-line-{idx}"))
            .role("listitem")
            .w_full()
            .justify_between()
            .gap(10.0)
            .py(8.0)
            .child(
                text(line.label.clone())
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                text(approx(line.tokens))
                    .font(TextStyle::new(14.0, 400.0).lh(20.0).features("'tnum' 1"))
                    .color(t.fg_secondary),
            );
        if idx < last_idx || r.companions_count > 0 {
            row_el = row_el
                .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
                .border_dash(3.0, 3.0);
        }
        list = list.child(row_el);
    }

    if r.companions_count > 0 {
        let plural = if r.companions_count == 1 { "" } else { "s" };
        list = list.child(
            row()
                .key("composer-meta/shake-review-companions")
                .role("listitem")
                .w_full()
                .justify_between()
                .gap(10.0)
                .py(8.0)
                .child(
                    text(format!(
                        "+ {} protocol companion{plural} (the tool call/result group of a selected message)",
                        r.companions_count
                    ))
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.fg_secondary)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
                )
                .child(
                    text(approx(r.companions_tokens))
                        .font(TextStyle::new(14.0, 400.0).lh(20.0).features("'tnum' 1"))
                        .color(t.fg_secondary),
                ),
        );
    }

    let mut scroll = col()
        .key("composer-meta/shake-review-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .pb(12.0)
        .child(list);

    if r.summary {
        scroll = scroll.child(warning_note(
            "Summary selected.",
            "Removing it loses part of the earlier conversation.",
            t,
        ));
    }
    if r.diagrams {
        scroll = scroll.child(warning_note(
            "Diagrams",
            "are cut out of their replies; the reply text stays, with a one-line marker where the diagram was.",
            t,
        ));
    }
    if r.cards {
        scroll = scroll.child(warning_note(
            "Pages, apps and shown files",
            "keep their card in your transcript; the model sees a one-line marker instead of their source.",
            t,
        ));
    }

    let retention = "Your transcript keeps everything. Removed items collapse to Removed from context with View original. There is no undo: send or attach something again to bring it back.";
    let s1 = retention.find("Removed from context").unwrap_or(0);
    let e1 = s1 + "Removed from context".len();
    let s2 = retention.find("View original").unwrap_or(0);
    let e2 = s2 + "View original".len();
    scroll = scroll.child(
        row()
            .mx(16.0)
            .mt(10.0)
            .px(12.0)
            .py(10.0)
            .radius(t.radius)
            .border(1.0, t.border)
            .child(
                rich(
                    retention,
                    vec![Span::new(s1, e1).bold(), Span::new(s2, e2).bold()],
                )
                .font(TextStyle::new(12.0, 400.0).lh(16.0))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
            ),
    );

    scroll
}

/// Shared Shake Context modal dialog (`ContextPicker` in `ContextPicker.tsx`).
pub fn context_picker(s: &State, cx: &mut Cx<State>) -> El {
    let cp = &s.meta.context_picker;
    if !cp.is_open() {
        return el().hidden(true);
    }
    let t = tok(cx);
    let can_close = cp.can_close();
    let is_review_or_pending = matches!(
        cp.phase,
        ContextPickerPhase::Review { .. } | ContextPickerPhase::Pending { .. }
    );
    let is_pending = matches!(cp.phase, ContextPickerPhase::Pending { .. });

    let title_str = if is_review_or_pending {
        "Review"
    } else {
        "Shake context"
    };
    let desc_str = match &cp.phase {
        ContextPickerPhase::Closed => String::new(),
        ContextPickerPhase::Loading => "Reading the active context…".to_owned(),
        ContextPickerPhase::Pick { snap, .. } => format!(
            "Active context · {} items · {} tokens",
            snap.items.len(),
            approx(u64::from(snap.estimated_tokens))
        ),
        ContextPickerPhase::Review { .. } | ContextPickerPhase::Pending { .. } => {
            "What leaves the model's context".to_owned()
        }
        ContextPickerPhase::Error { .. } => "Remove from context".to_owned(),
    };

    let mut header_top = row().w_full().items_center().justify_between().child(
        text(title_str)
            .key("composer-meta/shake-title")
            .role("heading")
            .level(2)
            .font(TextStyle::new(18.0, 600.0).lh(18.0))
            .color(t.fg_primary),
    );
    if can_close {
        header_top = header_top.child(
            row()
                .key("composer-meta/shake-close")
                .role("button")
                .label("Close")
                .focusable(true)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .size(28.0, 28.0)
                .center()
                .radius(t.radius - 4.0)
                .hover_fill(t.accent)
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    s.meta.context_picker.close();
                })
                .child(icons::x(16.0, t.fg_secondary)),
        );
    }

    let header = col()
        .w_full()
        .gap(6.0)
        .px(16.0)
        .pt(16.0)
        .pb(12.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(header_top)
        .child(
            text(desc_str)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.muted_foreground),
        );

    let (body, status_line, count, has_items, is_error_retry) = match &cp.phase {
        ContextPickerPhase::Closed => (el().hidden(true), None, 0, false, false),
        ContextPickerPhase::Loading => (el().h(40.0), None, 0, false, false),
        ContextPickerPhase::Error { message, retry } => (
            row().w_full().px(16.0).py(12.0).child(
                text(message.clone())
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(t.fg_primary)
                    .w_full()
                    .wrap(),
            ),
            None,
            0,
            false,
            *retry,
        ),
        ContextPickerPhase::Pick { snap, selected } => {
            let count = selected.len();
            let removing = selected_tokens(&snap.items, selected);
            let leaves = u64::from(snap.estimated_tokens).saturating_sub(removing);
            let status = if count > 0 {
                format!(
                    "{count} selected · {} tokens · leaves {}",
                    approx(removing),
                    approx(leaves)
                )
            } else {
                "Tick a category, or open one to pick items".to_owned()
            };
            let body = if snap.items.is_empty() {
                row().w_full().px(16.0).py(12.0).child(
                    text("Nothing in current context")
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .color(t.fg_primary),
                )
            } else {
                let cats = catalog(&snap.items);
                pick_body(s, &cats, selected, t)
            };
            (body, Some(status), count, !snap.items.is_empty(), false)
        }
        ContextPickerPhase::Review { snap, selected }
        | ContextPickerPhase::Pending { snap, selected } => {
            let count = selected.len();
            let removing = selected_tokens(&snap.items, selected);
            let leaves = u64::from(snap.estimated_tokens).saturating_sub(removing);
            let status = if count > 0 {
                format!(
                    "{count} selected · {} tokens · leaves {}",
                    approx(removing),
                    approx(leaves)
                )
            } else {
                "Tick a category, or open one to pick items".to_owned()
            };
            let cats = catalog(&snap.items);
            let body = review_body(&cats, &snap.items, selected, t);
            (body, Some(status), count, !snap.items.is_empty(), false)
        }
    };

    let mut footer = row()
        .w_full()
        .items_center()
        .justify_end()
        .gap(8.0)
        .px(16.0)
        .py(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border);

    if let Some(status) = status_line {
        footer = footer.child(
            text(status)
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .color(t.fg_primary)
                .live_region(LiveRegion::Polite)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        );
    }

    if is_error_retry {
        footer = footer.child(
            ui::button(
                cx,
                text("Review again"),
                ButtonVariant::Outline,
                ButtonSize::Default,
            )
            .key("composer-meta/shake-retry")
            .on_press(|s: &mut State, _tx: &mut Tx| {
                retry_inventory(s);
            }),
        );
    }

    if matches!(cp.phase, ContextPickerPhase::Review { .. }) && cp.targets.is_none() {
        footer = footer.child(
            ui::button(cx, text("Back"), ButtonVariant::Outline, ButtonSize::Default)
                .key("composer-meta/shake-back")
                .on_press(|s: &mut State, _tx: &mut Tx| {
                    if let ContextPickerPhase::Review { snap, selected } =
                        std::mem::take(&mut s.meta.context_picker.phase)
                    {
                        s.meta.context_picker.phase = ContextPickerPhase::Pick { snap, selected };
                    }
                }),
        );
    }

    footer = footer.child(
        ui::button(cx, text("Cancel"), ButtonVariant::Outline, ButtonSize::Default)
            .key("composer-meta/shake-cancel")
            .disabled(is_pending)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.meta.context_picker.close();
            }),
    );

    if matches!(cp.phase, ContextPickerPhase::Pick { .. }) && has_items {
        footer = footer.child(
            ui::button(
                cx,
                text("Review removal…"),
                ButtonVariant::Default,
                ButtonSize::Default,
            )
            .key("composer-meta/shake-review-btn")
            .disabled(count == 0)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                if let ContextPickerPhase::Pick { snap, selected } =
                    std::mem::take(&mut s.meta.context_picker.phase)
                {
                    if !selected.is_empty() {
                        s.meta.context_picker.phase =
                            ContextPickerPhase::Review { snap, selected };
                    } else {
                        s.meta.context_picker.phase = ContextPickerPhase::Pick { snap, selected };
                    }
                }
            }),
        );
    }

    if is_review_or_pending {
        let label = if is_pending {
            "Removing…"
        } else {
            "Remove from context"
        };
        footer = footer.child(
            ui::button(
                cx,
                text(label),
                ButtonVariant::Destructive,
                ButtonSize::Default,
            )
            .key("composer-meta/shake-confirm")
            .disabled(is_pending)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                confirm_removal(s);
            }),
        );
    }

    let content = col()
        .w(672.0) // `sm:max-w-2xl` = 42rem = 672px
        .max_w_full()
        .max_h(600.0)
        .radius(t.radius)
        .fill(t.background)
        .border(1.0, t.border)
        .modal_tx(can_close, |s: &mut State, _tx: &mut Tx| {
            s.meta.context_picker.close();
        })
        .on_escape(|s: &mut State, _tx: &mut Tx| {
            s.meta.context_picker.close();
        })
        .on_key_preview(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key != Key::Enter {
                return false;
            }
            match &s.meta.context_picker.phase {
                ContextPickerPhase::Pick { selected, .. } if !selected.is_empty() => {
                    if let ContextPickerPhase::Pick { snap, selected } =
                        std::mem::take(&mut s.meta.context_picker.phase)
                    {
                        s.meta.context_picker.phase =
                            ContextPickerPhase::Review { snap, selected };
                    }
                    true
                }
                ContextPickerPhase::Review { .. } => {
                    confirm_removal(s);
                    true
                }
                _ => false,
            }
        })
        .child(header)
        .child(body)
        .child(footer);

    ui::dialog(cx, "composer-meta/context-picker", true, content)
}
