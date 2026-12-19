//! Deck section card chrome, body dispatch, and embedded whiteboard deck card.
//!
//! Ported from `crates/desktop/ui/src/components/decks/DeckCardBody.tsx` and the section card
//! chrome in `crates/desktop/ui/src/components/decks/DeckView.tsx` (lines 670–948).
//!
//! Renders every Deck section card with complete parity:
//! - Card chrome (`rounded-xl border bg-layer-1/60 p-4`, focused accent border/ring,
//!   `.hover_group()` so secondary controls reveal smoothly without `on_hover` state mutations).
//! - Header:
//!   - Drag handle (`icons::raw::GRIP_VERTICAL`) wired for section reordering (plus `Move earlier`
//!     / `Move later` via `methods::DeckSectionMove`).
//!   - Section title (`section.title || "Untitled section"`), subtitle / kind / `data_key` pill,
//!     and live data freshness badge via `crate::deck::bind_badge::view`.
//!   - Hover-revealed metadata (`Rev N · author · relative age`).
//!   - Action buttons: Refresh (`DeckRuntimeControl::RunOnce`), Focus (`DeckFocus`), Inline Edit
//!     (title + content editor with optimistic CAS conflict detection `Reload latest` /
//!     `Overwrite` via `DeckSectionPatch`), and More dropdown (`Revision history`, `Move earlier`,
//!     `Move later`, `Copy link`, `Copy ID`, `Archive section`, `Delete section`).
//! - Card-level state banners:
//!   - Loading skeleton while deck detail is hydrating.
//!   - Stale-data banner (`detail.runtime.stale`) with Refresh trigger.
//!   - Untrusted-script approval banner (`!detail.trust.trusted && pending_script.is_some()`)
//!     with `Trust & Approve` (`DeckTrustSet`) and `Inspect script` (opens script drawer).
//!   - Error boundary banner with error detail and Retry button.
//! - Body dispatch across ALL 5 `SectionKind` variants:
//!   - `SectionKind::JsonRender` -> `surface_section::view`
//!   - `SectionKind::Openui` -> `openui_section::view`
//!   - `SectionKind::Note` -> `deck_markdown::view`
//!   - `SectionKind::Html` -> `html_section::view`
//!   - `SectionKind::Model3d` -> `surface_section::view_model3d`
//! - Collapsible inline Revision History panel (`history_section_id == Some(section.id)`)
//!   hydrated via `methods::DeckSectionHistory`.
//! - Also provides [`view_embedded_deck_card`] for whiteboard `CardKind::Deck` embeds
//!   (`DeckCardBody.tsx`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use rune::{Align, Cursor, Cx, El, Side, TextEdit, col, el, row, spacer, text};

use crate::app::State;
use crate::deck::{
    bind_badge, deck_markdown, html_section, openui_section, surface_section,
};
use crate::icons;
use crate::library::router::ViewHost;
use crate::theme::{text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, InputProps, TextareaProps, button_with, dropdown_menu_item,
    dropdown_menu_with, input_with, textarea_with,
};
use crate::wire::methods;
use crate::wire::types::{
    BindStatus, DeckSection, DecksRuntimeState, RuntimeControlOp, SectionKind, SectionRevision,
};

#[derive(Clone, Debug)]
struct SectionEditDraft {
    title: TextEdit,
    content: TextEdit,
    base_rev: u64,
    saving: bool,
    error: Option<String>,
    conflict: bool,
}

#[derive(Clone, Debug, Default)]
struct SectionHistoryCache {
    loading: bool,
    revisions: Vec<SectionRevision>,
    error: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct SectionTransientStore {
    edits: BTreeMap<(String, String), SectionEditDraft>,
    histories: BTreeMap<(String, String), SectionHistoryCache>,
    action_errors: BTreeMap<(String, String), String>,
    refreshing_decks: BTreeMap<String, bool>,
}

thread_local! {
    static SECTION_STORE: RefCell<SectionTransientStore> =
        RefCell::new(SectionTransientStore::default());
}

fn bump_rev(s: &mut State, key: &str) {
    let next = s.ui.highlighted_index(key).wrapping_add(1);
    s.ui.set_highlighted_index(key.to_owned(), next);
}

fn section_rev_key(deck_id: &str, section_id: &str) -> String {
    format!("deck:card:rev:{deck_id}:{section_id}")
}

fn kind_label(kind: SectionKind) -> &'static str {
    match kind {
        SectionKind::JsonRender => "Surface",
        SectionKind::Openui => "OpenUI",
        SectionKind::Note => "Note",
        SectionKind::Html => "HTML",
        SectionKind::Model3d => "3D",
    }
}

fn format_relative_age(unix_ms: i64) -> String {
    if unix_ms <= 0 {
        return String::new();
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let delta_secs = ((now_ms - unix_ms) / 1000).max(0);
    if delta_secs < 60 {
        "just now".to_owned()
    } else if delta_secs < 3600 {
        format!("{}m ago", delta_secs / 60)
    } else if delta_secs < 86_400 {
        format!("{}h ago", delta_secs / 3600)
    } else {
        format!("{}d ago", delta_secs / 86_400)
    }
}

fn format_author(by: &str) -> String {
    if by == "owner" {
        "you".to_owned()
    } else if let Some(rest) = by.strip_prefix("session:") {
        let short: String = rest.chars().take(8).collect();
        format!("agent {short}")
    } else if by.is_empty() {
        "system".to_owned()
    } else {
        by.to_owned()
    }
}

/// Frozen seam (`CONTRACT.md`): render a complete Deck section card (chrome, badges, actions,
/// state banners, inline editor, revision history, and body dispatch across all `SectionKind`s).
pub fn view_section(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    section: &DeckSection,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let rev_key = section_rev_key(deck_id, &section.id);
    let _rev = s.ui.highlighted_index(&rev_key);

    let entry = s.deck.open.get(deck_id);
    let detail = entry.and_then(|e| e.detail.as_ref());
    let deck_loading = entry.is_some_and(|e| e.loading) && detail.is_none();
    let deck_error = entry.and_then(|e| e.error.as_deref());
    let pinned = entry.is_some_and(|e| e.selected_snapshot_id.is_some());
    let edit_mode = entry.is_some_and(|e| e.edit_mode);
    let is_focused = detail
        .and_then(|d| d.doc.focus.as_ref())
        .is_some_and(|f| f.section == section.id);
    let history_open = entry
        .and_then(|e| e.history_section_id.as_deref())
        .is_some_and(|id| id == section.id);

    let (section_idx, section_count) = detail
        .map(|d| {
            let idx = d
                .doc
                .sections
                .iter()
                .position(|sec| sec.id == section.id)
                .unwrap_or(0);
            (idx, d.doc.sections.len())
        })
        .unwrap_or((0, 1));

    let bind_status = detail
        .and_then(|d| d.bind_report.iter().find(|b| b.section_id == section.id))
        .map(|b| b.status)
        .unwrap_or(BindStatus::Static);

    let stale = detail.is_some_and(|d| d.runtime.stale);
    let show_trust_banner = detail.is_some_and(|d| {
        !d.trust.trusted
            && d.pending_script.is_some()
            && d.runtime.state == DecksRuntimeState::WaitingApproval
            && section_idx == 0
    });

    let map_key = (deck_id.to_owned(), section.id.clone());
    let (edit_draft, history_cache, action_error, is_refreshing) = SECTION_STORE.with(|store| {
        let st = store.borrow();
        (
            st.edits.get(&map_key).cloned(),
            st.histories.get(&map_key).cloned(),
            st.action_errors.get(&map_key).cloned(),
            st.refreshing_decks.get(deck_id).copied().unwrap_or(false),
        )
    });

    let border_col = if is_focused {
        t.fg_accent.alpha(0.75)
    } else {
        t.border_default
    };

    let mut card = col()
        .key(format!("deck/section-card/{deck_id}/{}", section.id))
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .pad(if host.is_tiled() { 12.0 } else { 16.0 })
        .radius(12.0)
        .bg(t.bg_layer_1.alpha(0.65))
        .border(if is_focused { 1.5 } else { 1.0 }, border_col)
        .hover_group();

    // 1. Section Card Header Chrome
    card = card.child(view_section_header(
        s,
        cx,
        deck_id,
        section,
        bind_status,
        is_focused,
        pinned,
        edit_mode,
        edit_draft.is_some(),
        is_refreshing,
        section_idx,
        section_count,
        &rev_key,
    ));

    // 2. Card-level state banners (Loading, Stale, Untrusted Script, Error Boundary)
    if deck_loading {
        card = card.child(view_loading_skeleton(cx, deck_id, &section.id));
    }

    if stale && !pinned {
        let dk_ref = deck_id.to_owned();
        let rk_ref = rev_key.clone();
        card = card.child(
            row()
                .key(format!("deck/sec-stale/{deck_id}/{}", section.id))
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(8.0)
                .pad_xy(10.0, 6.0)
                .radius(6.0)
                .bg(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::render(&icons::raw::CLOCK, 13.0, t.status_warning_fg))
                .child(
                    text("Live data is stale — showing last captured frame.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_warning_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    button_with(
                        cx,
                        if is_refreshing { "Refreshing…" } else { "Refresh" },
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("deck/sec-stale-ref/{deck_id}/{}", section.id))
                            .disabled(is_refreshing),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        trigger_deck_run_once(st, &dk_ref, &rk_ref);
                    }),
                ),
        );
    }

    if show_trust_banner {
        let dk_trust = deck_id.to_owned();
        let dk_inspect = deck_id.to_owned();
        let rk_trust = rev_key.clone();
        card = card.child(
            row()
                .key(format!("deck/sec-untrusted/{deck_id}/{}", section.id))
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(8.0)
                .pad_xy(10.0, 8.0)
                .radius(6.0)
                .bg(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::render(&icons::raw::SHIELD_ALERT, 15.0, t.status_warning_fg))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text("Untrusted Deck script awaiting approval")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.status_warning_fg),
                        )
                        .child(
                            text("Review or grant trust before live collection and interactive actions run.")
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_secondary)
                                .wrap(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Review script",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("deck/sec-trust-review/{deck_id}/{}", section.id)),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        if let Some(e) = st.deck.open.get_mut(&dk_inspect) {
                            e.script_drawer_open = true;
                        }
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Trust deck",
                        ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                            .key(format!("deck/sec-trust-grant/{deck_id}/{}", section.id)),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        let dk_done = dk_trust.clone();
                        let rk_done = rk_trust.clone();
                        st.rpc.call::<methods::DeckTrustSet>(
                            (
                                dk_trust.clone(),
                                true,
                                Some("Approved from section card banner".to_owned()),
                            ),
                            move |st2, res, _tx| {
                                match res {
                                    Ok(trust) => {
                                        if let Some(entry) = st2.deck.open.get_mut(&dk_done)
                                            && let Some(det) = entry.detail.as_mut()
                                        {
                                            det.trust = trust;
                                            det.runtime.trusted = det.trust.trusted;
                                        }
                                    }
                                    Err(err) => {
                                        SECTION_STORE.with(|store| {
                                            store.borrow_mut().action_errors.insert(
                                                (dk_done.clone(), String::new()),
                                                err.to_string(),
                                            );
                                        });
                                    }
                                }
                                bump_rev(st2, &rk_done);
                            },
                        );
                    }),
                ),
        );
    }

    if let Some(err_msg) = action_error.as_deref().or(deck_error) {
        let dk_retry = deck_id.to_owned();
        let sk_retry = section.id.clone();
        let rk_retry = rev_key.clone();
        card = card.child(
            row()
                .key(format!("deck/sec-err/{deck_id}/{}", section.id))
                .w_full()
                .min_w(0.0)
                .items(Align::Start)
                .gap(8.0)
                .pad_xy(10.0, 8.0)
                .radius(6.0)
                .bg(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 14.0, t.status_danger_fg))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text("Section error")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.status_danger_fg),
                        )
                        .child(
                            text(err_msg)
                                .font(text_xs_mono(weight::NORMAL))
                                .color(t.fg_secondary)
                                .wrap(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Retry",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("deck/sec-err-retry/{deck_id}/{}", section.id)),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        SECTION_STORE.with(|store| {
                            store
                                .borrow_mut()
                                .action_errors
                                .remove(&(dk_retry.clone(), sk_retry.clone()));
                        });
                        trigger_deck_run_once(st, &dk_retry, &rk_retry);
                    }),
                ),
        );
    }

    // 3. Inline Section Editor OR Rendered Section Body across all 5 SectionKinds
    if let Some(draft) = edit_draft {
        card = card.child(view_inline_editor(
            cx,
            deck_id,
            section,
            &draft,
            &rev_key,
        ));
    } else if !deck_loading {
        let body = match section.kind {
            SectionKind::JsonRender => surface_section::view(s, cx, deck_id, section),
            SectionKind::Openui => openui_section::view(s, cx, deck_id, section),
            SectionKind::Note => deck_markdown::view(s, cx, deck_id, section),
            SectionKind::Html => html_section::view(s, cx, deck_id, section),
            SectionKind::Model3d => surface_section::view_model3d(s, cx, deck_id, section),
        };
        card = card.child(
            el()
                .key(format!("deck/sec-body/{deck_id}/{}", section.id))
                .w_full()
                .min_w(0.0)
                .child(body),
        );
    }

    // 4. Collapsible Inline Revision History Drawer
    if history_open {
        card = card.child(view_history_panel(
            cx,
            deck_id,
            section,
            history_cache.as_ref(),
            &rev_key,
        ));
    }

    card
}

#[allow(clippy::too_many_arguments)]
fn view_section_header(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    section: &DeckSection,
    bind_status: BindStatus,
    is_focused: bool,
    pinned: bool,
    edit_mode: bool,
    is_editing: bool,
    is_refreshing: bool,
    section_idx: usize,
    section_count: usize,
    rev_key: &str,
) -> El {
    let t = tok(cx);
    let title_str = if section.title.trim().is_empty() {
        "Untitled section"
    } else {
        section.title.trim()
    };

    // Drag handle (visible in edit mode or on card hover via `.group_opacity`).
    let drag_handle = el()
        .key(format!("deck/sec-drag/{deck_id}/{}", section.id))
        .pad_xy(2.0, 2.0)
        .radius(4.0)
        .cursor(Cursor::Grab)
        .group_opacity(if edit_mode { 0.8 } else { 0.0 }, 1.0)
        .a11y_label("Drag to reorder section")
        .child(icons::render(&icons::raw::GRIP_VERTICAL, 14.0, t.muted_foreground));

    // Title + subtitle / data_key + BindBadge freshness pill.
    let mut title_row = row()
        .items(Align::Center)
        .gap(6.0)
        .min_w(0.0)
        .child(
            text(title_str)
                .font(text_sm(weight::SEMIBOLD))
                .color(t.fg_primary)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            el()
                .pad_xy(5.0, 1.0)
                .radius(4.0)
                .bg(t.bg_layer_2.alpha(0.75))
                .child(
                    text(kind_label(section.kind))
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.muted_foreground),
                ),
        );

    if let Some(dk) = section.data_key.as_deref().filter(|k| !k.trim().is_empty()) {
        title_row = title_row.child(
            el()
                .pad_xy(5.0, 1.0)
                .radius(4.0)
                .bg(t.bg_layer_2.alpha(0.45))
                .border(1.0, t.border_subtle)
                .child(
                    text(dk)
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.muted_foreground)
                        .truncate(),
                ),
        );
    }

    title_row = title_row.child(bind_badge::view(s, cx, &bind_status));

    // Subtle hover-revealed revision attribution (`Rev N · author · age`).
    let age = format_relative_age(section.updated_at);
    let rev_meta = if age.is_empty() {
        format!("Rev {} · {}", section.rev, format_author(&section.updated_by))
    } else {
        format!(
            "Rev {} · {} · {age}",
            section.rev,
            format_author(&section.updated_by)
        )
    };
    let meta_line = text(rev_meta)
        .font(text_px(11.0, 14.0, weight::NORMAL))
        .color(t.muted_foreground)
        .group_opacity(0.0, 1.0)
        .truncate();

    let title_block = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(title_row)
        .child(meta_line);

    // Quick action buttons (Refresh, Focus, Edit) + More dropdown.
    let dk_ref = deck_id.to_owned();
    let rk_ref = rev_key.to_owned();
    let refresh_btn = icon_action_button(
        cx,
        format!("deck/sec-refresh/{deck_id}/{}", section.id),
        "Refresh deck data",
        &icons::raw::REFRESH_CW,
        is_refreshing || pinned,
        false,
        move |st, _tx| {
            trigger_deck_run_once(st, &dk_ref, &rk_ref);
        },
    )
    .group_opacity(if is_refreshing { 1.0 } else { 0.0 }, 1.0);

    let dk_focus = deck_id.to_owned();
    let sk_focus = section.id.clone();
    let rk_focus = rev_key.to_owned();
    let focus_btn = icon_action_button(
        cx,
        format!("deck/sec-focus/{deck_id}/{}", section.id),
        if is_focused {
            "Clear section focus"
        } else {
            "Focus section"
        },
        &icons::raw::FOCUS,
        false,
        is_focused,
        move |st, _tx| {
            let next_focus = if is_focused {
                None
            } else {
                Some(sk_focus.clone())
            };
            let dk_done = dk_focus.clone();
            let rk_done = rk_focus.clone();
            let nf_done = next_focus.clone();
            st.rpc.call::<methods::DeckFocus>(
                (dk_focus.clone(), next_focus),
                move |st2, res, _tx| {
                    if res.is_ok()
                        && let Some(entry) = st2.deck.open.get_mut(&dk_done)
                        && let Some(det) = entry.detail.as_mut()
                    {
                        det.doc.focus = nf_done.map(|sec| crate::wire::types::DeckFocus {
                            at: SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0),
                            by: "owner".to_owned(),
                            section: sec,
                        });
                    }
                    bump_rev(st2, &rk_done);
                },
            );
        },
    )
    .group_opacity(if is_focused { 1.0 } else { 0.0 }, 1.0);

    let dk_edit = deck_id.to_owned();
    let sec_edit = section.clone();
    let rk_edit = rev_key.to_owned();
    let edit_btn = icon_action_button(
        cx,
        format!("deck/sec-edit/{deck_id}/{}", section.id),
        if is_editing {
            "Close editor"
        } else {
            "Edit section"
        },
        &icons::raw::PENCIL,
        pinned,
        is_editing,
        move |st, _tx| {
            let key = (dk_edit.clone(), sec_edit.id.clone());
            SECTION_STORE.with(|store| {
                let mut st_ref = store.borrow_mut();
                if st_ref.edits.contains_key(&key) {
                    st_ref.edits.remove(&key);
                } else {
                    st_ref.edits.insert(
                        key,
                        SectionEditDraft {
                            title: TextEdit::new(&sec_edit.title),
                            content: TextEdit::new(&sec_edit.content),
                            base_rev: sec_edit.rev,
                            saving: false,
                            error: None,
                            conflict: false,
                        },
                    );
                }
            });
            bump_rev(st, &rk_edit);
        },
    )
    .group_opacity(if is_editing || edit_mode { 1.0 } else { 0.0 }, 1.0);

    let more_menu = view_section_more_menu(
        s,
        cx,
        deck_id,
        section,
        pinned,
        section_idx,
        section_count,
        rev_key,
    );

    row()
        .key(format!("deck/sec-hdr/{deck_id}/{}", section.id))
        .w_full()
        .min_w(0.0)
        .items(Align::Start)
        .gap(6.0)
        .child(drag_handle)
        .child(title_block)
        .child(
            row()
                .items(Align::Center)
                .gap(2.0)
                .child(refresh_btn)
                .child(focus_btn)
                .child(edit_btn)
                .child(more_menu),
        )
}

#[allow(clippy::too_many_arguments)]
fn view_section_more_menu(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    section: &DeckSection,
    pinned: bool,
    section_idx: usize,
    section_count: usize,
    rev_key: &str,
) -> El {
    let t = tok(cx);
    let menu_key = format!("deck/sec-more/{deck_id}/{}", section.id);
    let open = s.ui.is_open(&menu_key);

    let trigger = el()
        .key(format!("{menu_key}/trigger"))
        .pad_xy(5.0, 5.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .bg_hover(t.accent.alpha(0.6))
        .press_on_return()
        .group_opacity(if open { 1.0 } else { 0.0 }, 1.0)
        .a11y_label("Section actions")
        .child(icons::render(&icons::raw::ELLIPSIS, 14.0, t.muted_foreground));

    let mut entries: Vec<DropdownEntry> = Vec::new();

    // Revision history
    let dk_hist = deck_id.to_owned();
    let sk_hist = section.id.clone();
    let rk_hist = rev_key.to_owned();
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "history",
            "Revision history",
            DropdownMenuItemProps::default()
                .icon(icons::render(&icons::raw::ROTATE_CCW_CLOCK, 13.0, t.fg_secondary)),
            move |st, _tx| {
                toggle_section_history(st, &dk_hist, &sk_hist, &rk_hist);
            },
        )
        .into(),
    );

    // Move earlier
    if !pinned && section_idx > 0 {
        let dk_up = deck_id.to_owned();
        let sk_up = section.id.clone();
        let rk_up = rev_key.to_owned();
        let to_idx = (section_idx - 1) as u64;
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "move-up",
                "Move earlier",
                DropdownMenuItemProps::default()
                    .icon(icons::render(&icons::raw::ARROW_UP, 13.0, t.fg_secondary)),
                move |st, _tx| {
                    move_section(st, &dk_up, &sk_up, to_idx, &rk_up);
                },
            )
            .into(),
        );
    }

    // Move later
    if !pinned && section_idx + 1 < section_count {
        let dk_dn = deck_id.to_owned();
        let sk_dn = section.id.clone();
        let rk_dn = rev_key.to_owned();
        let to_idx = (section_idx + 1) as u64;
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "move-down",
                "Move later",
                DropdownMenuItemProps::default()
                    .icon(icons::render(&icons::raw::ARROW_DOWN, 13.0, t.fg_secondary)),
                move |st, _tx| {
                    move_section(st, &dk_dn, &sk_dn, to_idx, &rk_dn);
                },
            )
            .into(),
        );
    }

    entries.push(DropdownEntry::Separator);

    // Copy link
    let deep_link = format!("theuth://decks/{deck_id}#{}", section.id);
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "copy-link",
            "Copy link",
            DropdownMenuItemProps::default()
                .icon(icons::render(&icons::raw::LINK_2, 13.0, t.fg_secondary)),
            move |_st, tx| {
                tx.copy(deep_link.clone());
            },
        )
        .into(),
    );

    // Copy ID
    let sec_id_copy = section.id.clone();
    entries.push(
        dropdown_menu_item(
            cx,
            &menu_key,
            "copy-id",
            "Copy section ID",
            DropdownMenuItemProps::default()
                .icon(icons::render(&icons::raw::COPY, 13.0, t.fg_secondary)),
            move |_st, tx| {
                tx.copy(sec_id_copy.clone());
            },
        )
        .into(),
    );

    if !pinned {
        entries.push(DropdownEntry::Separator);

        // Archive section
        let dk_arch = deck_id.to_owned();
        let sk_arch = section.id.clone();
        let rev_arch = section.rev;
        let rk_arch = rev_key.to_owned();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "archive",
                "Archive section",
                DropdownMenuItemProps::default()
                    .icon(icons::render(&icons::raw::ARCHIVE, 13.0, t.fg_secondary)),
                move |st, _tx| {
                    let dk_d = dk_arch.clone();
                    let sk_d = sk_arch.clone();
                    let rk_d = rk_arch.clone();
                    st.rpc.call::<methods::DeckSectionArchive>(
                        (dk_arch.clone(), sk_arch.clone(), true, Some(rev_arch)),
                        move |st2, res, _tx| {
                            match res {
                                Ok(archived_sec) => {
                                    if let Some(entry) = st2.deck.open.get_mut(&dk_d)
                                        && let Some(det) = entry.detail.as_mut()
                                    {
                                        det.doc.sections.retain(|x| x.id != sk_d);
                                        det.doc.archived_sections.push(archived_sec);
                                    }
                                }
                                Err(err) => {
                                    SECTION_STORE.with(|store| {
                                        store
                                            .borrow_mut()
                                            .action_errors
                                            .insert((dk_d.clone(), sk_d.clone()), err.to_string());
                                    });
                                }
                            }
                            bump_rev(st2, &rk_d);
                        },
                    );
                },
            )
            .into(),
        );

        // Delete section
        let dk_del = deck_id.to_owned();
        let sk_del = section.id.clone();
        let rk_del = rev_key.to_owned();
        entries.push(
            dropdown_menu_item(
                cx,
                &menu_key,
                "delete",
                "Delete section",
                DropdownMenuItemProps::default()
                    .variant(crate::ui::DropdownItemVariant::Destructive)
                    .icon(icons::render(&icons::raw::TRASH, 13.0, t.destructive)),
                move |st, _tx| {
                    let dk_d = dk_del.clone();
                    let sk_d = sk_del.clone();
                    let rk_d = rk_del.clone();
                    st.rpc.call::<methods::DeckSectionDelete>(
                        (dk_del.clone(), sk_del.clone()),
                        move |st2, res, _tx| {
                            match res {
                                Ok(_) => {
                                    if let Some(entry) = st2.deck.open.get_mut(&dk_d)
                                        && let Some(det) = entry.detail.as_mut()
                                    {
                                        det.doc.sections.retain(|x| x.id != sk_d);
                                    }
                                }
                                Err(err) => {
                                    SECTION_STORE.with(|store| {
                                        store
                                            .borrow_mut()
                                            .action_errors
                                            .insert((dk_d.clone(), sk_d.clone()), err.to_string());
                                    });
                                }
                            }
                            bump_rev(st2, &rk_d);
                        },
                    );
                },
            )
            .into(),
        );
    }

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default()
            .side(Side::Bottom)
            .align(Align::End)
            .min_width(172.0),
    )
}

fn view_inline_editor(
    cx: &Cx<State>,
    deck_id: &str,
    section: &DeckSection,
    draft: &SectionEditDraft,
    rev_key: &str,
) -> El {
    let t = tok(cx);
    let dk_t = deck_id.to_owned();
    let sk_t = section.id.clone();
    let rk_t = rev_key.to_owned();

    // Handle inline editing directly against the thread-local draft via `.on_input_key` so
    // `card_body.rs` works immediately against the frozen `DeckLiveEntry` struct (see
    // `notes/library/deck-sections.md` §3 for optional `DeckLiveEntry.section_edits` `.on_edit`
    // binding for full IME/selection editing).
    let title_input = input_with(
        cx,
        format!("deck/sec-edit-title/{deck_id}/{}", section.id),
        &draft.title,
        InputProps::default()
            .placeholder("Section title")
            .disabled(draft.saving),
    )
    .on_input_key(move |st: &mut State, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
        let handled = match &ev.key {
            rune::Key::Escape => {
                SECTION_STORE.with(|store| {
                    store.borrow_mut().edits.remove(&(dk_t.clone(), sk_t.clone()));
                });
                true
            }
            rune::Key::Enter => {
                save_section_edit(st, &dk_t, &sk_t, false, &rk_t);
                return true;
            }
            rune::Key::Backspace => {
                SECTION_STORE.with(|store| {
                    if let Some(d) = store.borrow_mut().edits.get_mut(&(dk_t.clone(), sk_t.clone())) {
                        let mut cur = d.title.text.clone();
                        if ev.mods.cmd {
                            cur.clear();
                        } else {
                            cur.pop();
                        }
                        let len = cur.len();
                        d.title.replace_text(cur);
                        d.title.set_caret(len);
                    }
                });
                true
            }
            rune::Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                SECTION_STORE.with(|store| {
                    if let Some(d) = store.borrow_mut().edits.get_mut(&(dk_t.clone(), sk_t.clone())) {
                        let mut cur = d.title.text.clone();
                        cur.push_str(ch);
                        let len = cur.len();
                        d.title.replace_text(cur);
                        d.title.set_caret(len);
                    }
                });
                true
            }
            _ => false,
        };
        if handled {
            bump_rev(st, &rk_t);
            tx.instant();
        }
        handled
    });

    let dk_c = deck_id.to_owned();
    let sk_c = section.id.clone();
    let rk_c = rev_key.to_owned();
    let content_input = textarea_with(
        cx,
        format!("deck/sec-edit-body/{deck_id}/{}", section.id),
        &draft.content,
        TextareaProps::default()
            .placeholder("Section content")
            .min_height(120.0)
            .max_height(360.0)
            .disabled(draft.saving),
    )
    .on_input_key(move |st: &mut State, ev: &rune::KeyEvent, tx: &mut rune::Tx| {
        let handled = match &ev.key {
            rune::Key::Escape => {
                SECTION_STORE.with(|store| {
                    store.borrow_mut().edits.remove(&(dk_c.clone(), sk_c.clone()));
                });
                true
            }
            rune::Key::Enter if ev.mods.cmd || ev.mods.ctrl => {
                save_section_edit(st, &dk_c, &sk_c, false, &rk_c);
                return true;
            }
            rune::Key::Enter => {
                SECTION_STORE.with(|store| {
                    if let Some(d) = store.borrow_mut().edits.get_mut(&(dk_c.clone(), sk_c.clone())) {
                        let mut cur = d.content.text.clone();
                        cur.push('\n');
                        let len = cur.len();
                        d.content.replace_text(cur);
                        d.content.set_caret(len);
                    }
                });
                true
            }
            rune::Key::Backspace => {
                SECTION_STORE.with(|store| {
                    if let Some(d) = store.borrow_mut().edits.get_mut(&(dk_c.clone(), sk_c.clone())) {
                        let mut cur = d.content.text.clone();
                        if ev.mods.cmd {
                            cur.clear();
                        } else {
                            cur.pop();
                        }
                        let len = cur.len();
                        d.content.replace_text(cur);
                        d.content.set_caret(len);
                    }
                });
                true
            }
            rune::Key::Text(ch) if !ev.mods.cmd && !ev.mods.ctrl => {
                SECTION_STORE.with(|store| {
                    if let Some(d) = store.borrow_mut().edits.get_mut(&(dk_c.clone(), sk_c.clone())) {
                        let mut cur = d.content.text.clone();
                        cur.push_str(ch);
                        let len = cur.len();
                        d.content.replace_text(cur);
                        d.content.set_caret(len);
                    }
                });
                true
            }
            _ => false,
        };
        if handled {
            bump_rev(st, &rk_c);
            tx.instant();
        }
        handled
    });

    let mut form = col()
        .key(format!("deck/sec-editor/{deck_id}/{}", section.id))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(title_input)
        .child(content_input);

    // Optimistic CAS conflict banner (`Reload latest` / `Overwrite`).
    if draft.conflict {
        let dk_rel = deck_id.to_owned();
        let sec_rel = section.clone();
        let rk_rel = rev_key.to_owned();
        let dk_ovr = deck_id.to_owned();
        let sk_ovr = section.id.clone();
        let rk_ovr = rev_key.to_owned();

        form = form.child(
            row()
                .key(format!("deck/sec-conflict/{deck_id}/{}", section.id))
                .w_full()
                .min_w(0.0)
                .items(Align::Center)
                .gap(8.0)
                .pad_xy(10.0, 6.0)
                .radius(6.0)
                .bg(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::render(&icons::raw::TRIANGLE_ALERT, 13.0, t.status_warning_fg))
                .child(
                    text("Section changed on the server while you were editing.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.status_warning_fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    button_with(
                        cx,
                        "Reload latest",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("deck/sec-conflict-reload/{deck_id}/{}", section.id)),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        SECTION_STORE.with(|store| {
                            store.borrow_mut().edits.insert(
                                (dk_rel.clone(), sec_rel.id.clone()),
                                SectionEditDraft {
                                    title: TextEdit::new(&sec_rel.title),
                                    content: TextEdit::new(&sec_rel.content),
                                    base_rev: sec_rel.rev,
                                    saving: false,
                                    error: None,
                                    conflict: false,
                                },
                            );
                        });
                        bump_rev(st, &rk_rel);
                    }),
                )
                .child(
                    button_with(
                        cx,
                        "Overwrite",
                        ButtonProps::new(ButtonVariant::Destructive, ButtonSize::Xs)
                            .key(format!("deck/sec-conflict-overwrite/{deck_id}/{}", section.id)),
                    )
                    .on_press(move |st: &mut State, _tx| {
                        save_section_edit(st, &dk_ovr, &sk_ovr, true, &rk_ovr);
                    }),
                ),
        );
    } else if let Some(err) = &draft.error {
        form = form.child(
            text(err.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.status_danger_fg)
                .wrap(),
        );
    }

    let dk_cancel = deck_id.to_owned();
    let sk_cancel = section.id.clone();
    let rk_cancel = rev_key.to_owned();
    let dk_save = deck_id.to_owned();
    let sk_save = section.id.clone();
    let rk_save = rev_key.to_owned();

    form = form.child(
        row()
            .w_full()
            .items(Align::Center)
            .gap(6.0)
            .child(spacer())
            .child(
                button_with(
                    cx,
                    "Cancel",
                    ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Sm)
                        .key(format!("deck/sec-edit-cancel/{deck_id}/{}", section.id))
                        .disabled(draft.saving),
                )
                .on_press(move |st: &mut State, _tx| {
                    SECTION_STORE.with(|store| {
                        store
                            .borrow_mut()
                            .edits
                            .remove(&(dk_cancel.clone(), sk_cancel.clone()));
                    });
                    bump_rev(st, &rk_cancel);
                }),
            )
            .child(
                button_with(
                    cx,
                    if draft.saving { "Saving…" } else { "Save" },
                    ButtonProps::new(ButtonVariant::Default, ButtonSize::Sm)
                        .key(format!("deck/sec-edit-save/{deck_id}/{}", section.id))
                        .disabled(draft.saving),
                )
                .on_press(move |st: &mut State, _tx| {
                    save_section_edit(st, &dk_save, &sk_save, false, &rk_save);
                }),
            ),
    );

    form
}

fn save_section_edit(
    s: &mut State,
    deck_id: &str,
    section_id: &str,
    force_overwrite: bool,
    rev_key: &str,
) {
    let key = (deck_id.to_owned(), section_id.to_owned());
    let payload = SECTION_STORE.with(|store| {
        let mut st = store.borrow_mut();
        let d = st.edits.get_mut(&key)?;
        d.saving = true;
        d.error = None;
        d.conflict = false;
        Some((
            d.title.text.clone(),
            d.content.text.clone(),
            if force_overwrite { None } else { Some(d.base_rev) },
        ))
    });
    let Some((title, content, expected_rev)) = payload else {
        return;
    };
    bump_rev(s, rev_key);

    let dk_done = deck_id.to_owned();
    let sk_done = section_id.to_owned();
    let rk_done = rev_key.to_owned();
    s.rpc.call::<methods::DeckSectionPatch>(
        (
            deck_id.to_owned(),
            section_id.to_owned(),
            expected_rev,
            Some(title),
            Some(content),
            None,
            None,
            Some("Edited section".to_owned()),
            None,
            None,
            None,
        ),
        move |st, res, _tx| {
            match res {
                Ok(updated) => {
                    if let Some(entry) = st.deck.open.get_mut(&dk_done)
                        && let Some(det) = entry.detail.as_mut()
                        && let Some(slot) = det.doc.sections.iter_mut().find(|x| x.id == sk_done)
                    {
                        *slot = updated;
                    }
                    SECTION_STORE.with(|store| {
                        store
                            .borrow_mut()
                            .edits
                            .remove(&(dk_done.clone(), sk_done.clone()));
                    });
                }
                Err(err) => {
                    let msg = err.to_string();
                    let is_conflict = msg.to_ascii_lowercase().contains("conflict")
                        || msg.to_ascii_lowercase().contains("expected_rev")
                        || msg.to_ascii_lowercase().contains("revision");
                    SECTION_STORE.with(|store| {
                        if let Some(d) = store
                            .borrow_mut()
                            .edits
                            .get_mut(&(dk_done.clone(), sk_done.clone()))
                        {
                            d.saving = false;
                            d.conflict = is_conflict;
                            d.error = Some(msg);
                        }
                    });
                }
            }
            bump_rev(st, &rk_done);
        },
    );
}

fn view_history_panel(
    cx: &Cx<State>,
    deck_id: &str,
    section: &DeckSection,
    cache: Option<&SectionHistoryCache>,
    rev_key: &str,
) -> El {
    let t = tok(cx);
    let dk_close = deck_id.to_owned();
    let rk_close = rev_key.to_owned();

    let mut panel = col()
        .key(format!("deck/sec-history/{deck_id}/{}", section.id))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .pad(10.0)
        .radius(8.0)
        .bg(t.bg_layer_2.alpha(0.45))
        .border(1.0, t.border_subtle)
        .child(
            row()
                .w_full()
                .items(Align::Center)
                .gap(6.0)
                .child(icons::render(&icons::raw::ROTATE_CCW_CLOCK, 13.0, t.muted_foreground))
                .child(
                    text("Revision history")
                        .font(text_xs(weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    el()
                        .key(format!("deck/sec-hist-close/{deck_id}/{}", section.id))
                        .pad_xy(4.0, 4.0)
                        .radius(4.0)
                        .cursor(Cursor::Pointer)
                        .bg_hover(t.accent.alpha(0.5))
                        .press_on_return()
                        .a11y_label("Close revision history")
                        .on_press(move |st: &mut State, _tx| {
                            if let Some(entry) = st.deck.open.get_mut(&dk_close) {
                                entry.history_section_id = None;
                            }
                            bump_rev(st, &rk_close);
                        })
                        .child(icons::render(&icons::raw::X, 12.0, t.muted_foreground)),
                ),
        );

    match cache {
        None | Some(SectionHistoryCache { loading: true, .. }) => {
            panel = panel.child(
                row()
                    .items(Align::Center)
                    .gap(6.0)
                    .child(icons::render(&icons::raw::LOADER_CIRCLE, 12.0, t.muted_foreground))
                    .child(
                        text("Loading revisions…")
                            .font(text_xs(weight::NORMAL))
                            .color(t.muted_foreground),
                    ),
            );
        }
        Some(SectionHistoryCache {
            error: Some(err), ..
        }) => {
            panel = panel.child(
                text(err.clone())
                    .font(text_xs(weight::NORMAL))
                    .color(t.status_danger_fg)
                    .wrap(),
            );
        }
        Some(SectionHistoryCache { revisions, .. }) if revisions.is_empty() => {
            panel = panel.child(
                text("No revisions recorded yet.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.muted_foreground),
            );
        }
        Some(SectionHistoryCache { revisions, .. }) => {
            for rev in revisions.iter().rev().take(8) {
                let summary = if rev.summary.trim().is_empty() {
                    "Updated section"
                } else {
                    rev.summary.trim()
                };
                panel = panel.child(
                    row()
                        .key(format!(
                            "deck/sec-hist-row/{deck_id}/{}/r{}",
                            section.id, rev.rev
                        ))
                        .w_full()
                        .min_w(0.0)
                        .items(Align::Center)
                        .gap(8.0)
                        .pad_xy(6.0, 4.0)
                        .radius(4.0)
                        .bg(t.bg_layer_1.alpha(0.5))
                        .child(
                            text(format!("r{}", rev.rev))
                                .font(text_xs_mono(weight::SEMIBOLD))
                                .color(t.fg_accent),
                        )
                        .child(
                            text(summary)
                                .font(text_xs(weight::NORMAL))
                                .color(t.fg_primary)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(format!(
                                "{} · {}",
                                format_author(&rev.by),
                                format_relative_age(rev.at)
                            ))
                            .font(text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.muted_foreground),
                        ),
                );
            }
        }
    }

    panel
}

fn toggle_section_history(s: &mut State, deck_id: &str, section_id: &str, rev_key: &str) {
    let already_open = s
        .deck
        .open
        .get(deck_id)
        .and_then(|e| e.history_section_id.as_deref())
        .is_some_and(|id| id == section_id);

    if let Some(entry) = s.deck.open.get_mut(deck_id) {
        entry.history_section_id = if already_open {
            None
        } else {
            Some(section_id.to_owned())
        };
    }
    if already_open {
        bump_rev(s, rev_key);
        return;
    }

    let key = (deck_id.to_owned(), section_id.to_owned());
    SECTION_STORE.with(|store| {
        store.borrow_mut().histories.insert(
            key.clone(),
            SectionHistoryCache {
                loading: true,
                revisions: Vec::new(),
                error: None,
            },
        );
    });
    bump_rev(s, rev_key);

    let rk_done = rev_key.to_owned();
    s.rpc.call::<methods::DeckSectionHistory>(
        (deck_id.to_owned(), section_id.to_owned()),
        move |st, res, _tx| {
            SECTION_STORE.with(|store| {
                let mut st_ref = store.borrow_mut();
                match res {
                    Ok(revisions) => {
                        st_ref.histories.insert(
                            key.clone(),
                            SectionHistoryCache {
                                loading: false,
                                revisions,
                                error: None,
                            },
                        );
                    }
                    Err(err) => {
                        st_ref.histories.insert(
                            key.clone(),
                            SectionHistoryCache {
                                loading: false,
                                revisions: Vec::new(),
                                error: Some(err.to_string()),
                            },
                        );
                    }
                }
            });
            bump_rev(st, &rk_done);
        },
    );
}

fn move_section(s: &mut State, deck_id: &str, section_id: &str, to_index: u64, rev_key: &str) {
    let dk_done = deck_id.to_owned();
    let sk_done = section_id.to_owned();
    let rk_done = rev_key.to_owned();
    s.rpc.call::<methods::DeckSectionMove>(
        (deck_id.to_owned(), section_id.to_owned(), to_index),
        move |st, res, _tx| {
            match res {
                Ok(order) => {
                    if let Some(entry) = st.deck.open.get_mut(&dk_done)
                        && let Some(det) = entry.detail.as_mut()
                    {
                        let mut by_id: BTreeMap<String, DeckSection> = det
                            .doc
                            .sections
                            .drain(..)
                            .map(|sec| (sec.id.clone(), sec))
                            .collect();
                        for id in order {
                            if let Some(sec) = by_id.remove(&id) {
                                det.doc.sections.push(sec);
                            }
                        }
                        for (_, rem) in by_id {
                            det.doc.sections.push(rem);
                        }
                    }
                }
                Err(err) => {
                    SECTION_STORE.with(|store| {
                        store
                            .borrow_mut()
                            .action_errors
                            .insert((dk_done.clone(), sk_done.clone()), err.to_string());
                    });
                }
            }
            bump_rev(st, &rk_done);
        },
    );
}

fn trigger_deck_run_once(s: &mut State, deck_id: &str, rev_key: &str) {
    SECTION_STORE.with(|store| {
        store
            .borrow_mut()
            .refreshing_decks
            .insert(deck_id.to_owned(), true);
    });
    bump_rev(s, rev_key);

    let dk_done = deck_id.to_owned();
    let rk_done = rev_key.to_owned();
    s.rpc.call::<methods::DeckRuntimeControl>(
        (deck_id.to_owned(), RuntimeControlOp::RunOnce),
        move |st, res, _tx| {
            SECTION_STORE.with(|store| {
                store.borrow_mut().refreshing_decks.remove(&dk_done);
            });
            if let Ok(runtime) = res
                && let Some(entry) = st.deck.open.get_mut(&dk_done)
                && let Some(det) = entry.detail.as_mut()
            {
                det.runtime = runtime;
            }
            bump_rev(st, &rk_done);
        },
    );
}

fn icon_action_button(
    cx: &Cx<State>,
    key: String,
    a11y: &str,
    icon: &'static rune::Icon,
    disabled: bool,
    active: bool,
    on_press: impl Fn(&mut State, &mut rune::Tx) + 'static,
) -> El {
    let t = tok(cx);
    let fg = if active {
        t.fg_accent
    } else if disabled {
        t.muted_foreground.alpha(0.45)
    } else {
        t.muted_foreground
    };
    let mut btn = el()
        .key(key)
        .pad_xy(5.0, 5.0)
        .radius(6.0)
        .bg(if active {
            t.fg_accent.alpha(0.14)
        } else {
            rune::Color::TRANSPARENT
        })
        .a11y_label(a11y)
        .child(icons::render(icon, 13.5, fg));

    if !disabled {
        btn = btn
            .cursor(Cursor::Pointer)
            .bg_hover(t.accent.alpha(0.6))
            .press_on_return()
            .on_press(on_press);
    }
    btn
}

fn view_loading_skeleton(cx: &Cx<State>, deck_id: &str, section_id: &str) -> El {
    let t = tok(cx);
    col()
        .key(format!("deck/sec-skeleton/{deck_id}/{section_id}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(el().w_full().h(16.0).radius(4.0).bg(t.muted.alpha(0.35)))
        .child(el().w_full().h(56.0).radius(6.0).bg(t.muted.alpha(0.25)))
}

/// Whiteboard embedded Deck card (`DeckCardBody.tsx`): renders a compact Deck card with status
/// dot, section preview (or targeted `section_id`), and `Open deck` button.
pub fn view_embedded_deck_card(
    s: &State,
    cx: &mut Cx<State>,
    deck_id: &str,
    section_id: Option<&str>,
    host: &ViewHost,
) -> El {
    let t = tok(cx);
    let entry = s.deck.open.get(deck_id);
    let detail = entry.and_then(|e| e.detail.as_ref());

    let Some(det) = detail else {
        return col()
            .key(format!("deck/embed-loading/{deck_id}"))
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .pad(12.0)
            .child(
                row()
                    .items(Align::Center)
                    .gap(6.0)
                    .child(icons::render(&icons::raw::LOADER_CIRCLE, 13.0, t.muted_foreground))
                    .child(
                        text("Loading deck…")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.muted_foreground),
                    ),
            );
    };

    let target_section = section_id
        .and_then(|sid| det.doc.sections.iter().find(|sec| sec.id == sid))
        .or_else(|| det.doc.sections.first());

    let status_color = match det.runtime.state {
        DecksRuntimeState::Streaming | DecksRuntimeState::Starting => t.status_success_fg,
        DecksRuntimeState::Error => t.status_danger_fg,
        DecksRuntimeState::WaitingApproval | DecksRuntimeState::Paused => t.status_warning_fg,
        DecksRuntimeState::Stopped | DecksRuntimeState::ScheduledIdle => t.muted_foreground,
    };

    let dk_open = deck_id.to_owned();
    let header = row()
        .w_full()
        .min_w(0.0)
        .items(Align::Center)
        .gap(6.0)
        .child(
            el()
                .w(7.0)
                .h(7.0)
                .radius(999.0)
                .bg(status_color),
        )
        .child(
            text(if det.doc.title.trim().is_empty() {
                "Untitled Deck"
            } else {
                det.doc.title.trim()
            })
            .font(text_xs(weight::SEMIBOLD))
            .color(t.fg_primary)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
        )
        .child(
            button_with(
                cx,
                "Open deck",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("deck/embed-open/{deck_id}")),
            )
            .on_press(move |st: &mut State, tx| {
                crate::app::navigate_view(st, format!("/decks/{dk_open}"), tx);
            }),
        );

    let mut card = col()
        .key(format!("deck/embed-card/{deck_id}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .pad(10.0)
        .child(header);

    if let Some(sec) = target_section {
        card = card.child(view_section(s, cx, deck_id, sec, host));
    } else {
        card = card.child(
            text("This deck has no sections yet.")
                .font(text_xs(weight::NORMAL))
                .color(t.muted_foreground),
        );
    }

    card
}
