//! Virtualized `SessionList` (`El::virtual_rows`), remembered scroll offset per Space, and
//! `"N running elsewhere"` pill.
//!
//! Ports `components/sidebar/SessionList.tsx` and `components/sidebar/useRememberedScroll.ts`.
//! Owned by the `sidebar-list` lane.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use rune::{
    Align, Color, Cursor, Cx, El, GrowthSpec, ScrollPos, ScrollSource, ScrollSpec, Side, Tx, col,
    el, row, text,
};

use crate::app::State;
use crate::icons;
use crate::new_chat::pickers::MAIN_ID;
use crate::sidebar::agent_tree::agent_tree_row;
use crate::sidebar::indicators;
use crate::sidebar::project_header::{ProjectMenuTarget, project_header_row};
use crate::sidebar::rail_popover::{open_session_across_lenses, running_elsewhere_sessions};
use crate::sidebar::session_item::session_item_row;
use crate::sidebar::session_tree::Row;
use crate::sidebar::store::{rebuild_rows, refresh_sessions};
use crate::sidebar::workspaces::switch_space;
use crate::theme::{Tok, radius, text_px, text_xs, tok, weight};
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, PopoverProps, button_with, popover_with,
};

/// Scroll viewport element key used by `Tx::scroll_to_y` for remembered scroll restoration.
pub const SESSION_LIST_SCROLL_KEY: &str = "sidebar/session-list-scroll";

/// Estimated average row height (px) for `El::virtual_rows`.
const ESTIMATED_ROW_HEIGHT: f32 = 40.0;

/// State owned by the `sidebar-list` lane (`State::sidebar.list`).
#[derive(Default)]
pub struct ListState {
    /// Collapsed project names (`""` = Ungrouped bucket).
    pub collapsed_projects: BTreeSet<String>,
    pub archived_open: bool,
    pub selected_ids: BTreeSet<String>,
    pub anchor_id: Option<String>,
    pub bulk_delete_open: bool,
    pub bulk_busy: bool,
    /// Remembered vertical scroll offset (`y`) per Space id (`useRememberedScroll.ts`).
    pub scroll_by_space: BTreeMap<String, f32>,
    pub project_menu_target: Option<ProjectMenuTarget>,
    /// True while the `"N running elsewhere"` dropdown menu is open.
    pub(crate) elsewhere_menu_open: bool,
    /// In-flight bulk archive/delete counters for `Promise.allSettled` failed-subset retention.
    pub(crate) bulk_pending: usize,
    pub(crate) bulk_failed: BTreeSet<String>,
    pub(crate) bulk_op: Option<&'static str>,
}

/// Active space key used for `scroll_by_space` bookkeeping (normalizes empty to `MAIN_ID`).
fn current_space_key(s: &State) -> String {
    if s.pickers.active_lens_id.is_empty() {
        MAIN_ID.to_string()
    } else {
        s.pickers.active_lens_id.clone()
    }
}

/// True when a non-Main / non-All Space lens is active.
fn is_scoped_space(s: &State) -> bool {
    let id = s.pickers.active_lens_id.as_str();
    !id.is_empty() && id != MAIN_ID && id != "all"
}

/// Stable zero-allocation row key extracted from a flattened [`Row`].
fn row_key(row_item: &Row) -> &str {
    match row_item {
        Row::Header { key, .. }
        | Row::Project { key, .. }
        | Row::Session { key, .. }
        | Row::AgentTree { key, .. }
        | Row::ArchivedToggle { key, .. } => key.as_str(),
    }
}

/// Render the `"N running elsewhere"` pill banner (`SessionList.tsx:639-689`):
/// - When 1 session is running elsewhere, clicking opens it directly across spaces.
/// - When >1 sessions are running elsewhere, clicking opens a `w-64` dropdown listing each session.
fn running_elsewhere_banner(s: &State, cx: &mut Cx<State>, t: Tok, count: usize) -> El {
    let open = count != 1 && s.sidebar.list.elsewhere_menu_open;
    let items = if open {
        running_elsewhere_sessions(s)
    } else {
        Vec::new()
    };
    let shown_count = items.len().max(count);
    let label = format!("{shown_count} running elsewhere");

    let base_pill = row()
        .key("sidebar/running-elsewhere")
        .role("button")
        .label(label.clone())
        .items_center()
        .gap(6.0)
        .px(10.0)
        .py(2.0)
        .max_w_full()
        .radius(radius::FULL)
        .fill(t.bg_layer_2)
        .border(1.0, t.border_subtle)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .hover_fill(t.accent)
        .press_fill(t.accent.alpha(0.85))
        .child(indicators::pulse_dot(6.0, t.status_success_fg))
        .child(
            text(label)
                .font(text_px(11.0, 16.0, weight::NORMAL))
                .color(t.fg_secondary)
                .truncate(),
        );

    let control = if count == 1 {
        base_pill.on_press(|s: &mut State, tx: &mut Tx| {
            s.sidebar.list.elsewhere_menu_open = false;
            let target = running_elsewhere_sessions(s)
                .into_iter()
                .next()
                .map(|only| (only.id.clone(), only.project.clone()));
            if let Some((nav_id, nav_proj)) = target {
                open_session_across_lenses(s, nav_id, nav_proj, tx);
            } else {
                switch_space(s, MAIN_ID, tx);
            }
        })
    } else {
        let trigger = base_pill.on_press(|s: &mut State, _tx: &mut Tx| {
            s.sidebar.list.elsewhere_menu_open = !s.sidebar.list.elsewhere_menu_open;
        });

        let mut list = col()
            .key("sidebar/running-elsewhere-menu/list")
            .w_full()
            .gap(1.0);

        if open {
            if items.is_empty() {
                list = list.child(
                    row()
                        .key("sidebar/running-elsewhere-menu/main")
                        .role("menuitem")
                        .label("Switch to Main space")
                        .w_full()
                        .h(30.0)
                        .px(8.0)
                        .gap(8.0)
                        .items_center()
                        .radius(6.0)
                        .fill(Color::TRANSPARENT)
                        .hover_fill(t.accent)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .on_press(|s: &mut State, tx: &mut Tx| {
                            s.sidebar.list.elsewhere_menu_open = false;
                            switch_space(s, MAIN_ID, tx);
                        })
                        .child(
                            text("Switch to Main space")
                                .font(text_xs(weight::NORMAL))
                                .color(t.foreground),
                        ),
                );
            } else {
                for sess in &items {
                    let title = if sess.title.trim().is_empty() {
                        "Untitled chat".to_owned()
                    } else {
                        sess.title.trim().to_owned()
                    };
                    let proj_label = sess.project.as_deref().unwrap_or("Unfiled").to_owned();
                    let nav_id = sess.id.clone();
                    let nav_proj = sess.project.clone();
                    list = list.child(
                        row()
                            .key(format!("sidebar/running-elsewhere-menu/{}", sess.id))
                            .role("menuitem")
                            .label(title.clone())
                            .w_full()
                            .h(30.0)
                            .px(8.0)
                            .gap(8.0)
                            .items_center()
                            .radius(6.0)
                            .fill(Color::TRANSPARENT)
                            .hover_fill(t.accent)
                            .press_fill(t.accent.alpha(0.85))
                            .cursor(Cursor::Pointer)
                            .focusable(true)
                            .press_on_return()
                            .on_press(move |s: &mut State, tx: &mut Tx| {
                                s.sidebar.list.elsewhere_menu_open = false;
                                open_session_across_lenses(s, nav_id.clone(), nav_proj.clone(), tx);
                            })
                            .child(indicators::pulse_dot(6.0, t.status_success_fg))
                            .child(
                                text(title)
                                    .font(text_xs(weight::NORMAL))
                                    .color(t.popover_foreground)
                                    .grow(1.0)
                                    .min_w(0.0)
                                    .truncate(),
                            )
                            .child(
                                text(proj_label)
                                    .font(text_px(10.0, 14.0, weight::NORMAL))
                                    .color(t.fg_tertiary),
                            ),
                    );
                }
            }
        }

        popover_with(
            cx,
            "sidebar/running-elsewhere-popover",
            open,
            trigger,
            list,
            PopoverProps::default()
                .side(Side::Bottom)
                .align(Align::Start)
                .side_offset(4.0)
                .width(Some(256.0))
                .max_height(320.0)
                .padding(4.0)
                .a11y_label("Chats running in other spaces")
                .wire_trigger_toggle(false)
                .on_close(|s: &mut State, _tx: &mut Tx| {
                    s.sidebar.list.elsewhere_menu_open = false;
                }),
        )
    };

    row()
        .key("sidebar/running-elsewhere-wrap")
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .pt(8.0)
        .pb(4.0)
        .child(control)
}

/// Subtle loading placeholder shown while the initial `list_sessions` fetch is in flight.
fn loading_view(t: Tok) -> El {
    const BAR_WIDTHS: [f32; 5] = [164.0, 196.0, 138.0, 178.0, 148.0];
    let mut list = col()
        .key("sidebar/session-list-loading")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .px(10.0)
        .pt(12.0)
        .gap(8.0);

    for (idx, w) in BAR_WIDTHS.into_iter().enumerate() {
        list = list.child(
            row()
                .key(format!("sidebar/session-list-skeleton/{idx}"))
                .w_full()
                .h(32.0)
                .px(8.0)
                .items_center()
                .radius(8.0)
                .fill(t.bg_layer_2.alpha(0.45))
                .child(
                    el().w(w)
                        .max_w_full()
                        .h(10.0)
                        .radius(radius::FULL)
                        .fill(t.bg_layer_3.alpha(0.45)),
                ),
        );
    }

    list.child(
        row()
            .key("sidebar/session-list-loading-label")
            .w_full()
            .pt(6.0)
            .gap(6.0)
            .items_center()
            .justify_center()
            .child(icons::loader_2(14.0, t.fg_tertiary))
            .child(
                text("Loading chats\u{2026}")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            ),
    )
}

/// Error banner shown when `list_sessions` fails and there are no cached rows to show.
fn error_view(cx: &mut Cx<State>, t: Tok, message: &str) -> El {
    let retry_btn = button_with(
        cx,
        vec![
            icons::refresh_cw(14.0, t.foreground),
            text("Retry")
                .font(text_xs(weight::MEDIUM))
                .color(t.foreground),
        ],
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
            .key("sidebar/session-list/retry")
            .has_svg(true),
    )
    .on_press(|s: &mut State, _tx: &mut Tx| {
        refresh_sessions(s);
    });

    col()
        .key("sidebar/session-list-error")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .px(12.0)
        .py(16.0)
        .items_center()
        .justify_center()
        .child(
            col()
                .w_full()
                .padding(12.0)
                .gap(8.0)
                .radius(8.0)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border.alpha(0.35))
                .child(
                    row()
                        .w_full()
                        .gap(6.0)
                        .items_center()
                        .child(icons::alert_circle(14.0, t.status_danger_fg))
                        .child(
                            text("Could not load chats")
                                .font(text_xs(weight::SEMIBOLD))
                                .color(t.status_danger_fg)
                                .grow(1.0)
                                .min_w(0.0)
                                .truncate(),
                        ),
                )
                .child(
                    text(message)
                        .font(text_px(11.0, 16.0, weight::NORMAL))
                        .color(t.status_danger_fg)
                        .wrap(),
                )
                .child(row().w_full().pt(2.0).child(retry_btn)),
        )
}

/// Centered subtle empty state (`"No chats yet"`, or space-scoped hint with `"Show all spaces"`).
fn empty_view(s: &State, cx: &mut Cx<State>, t: Tok) -> El {
    let mut container = col()
        .key("sidebar/session-list-empty")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .px(16.0)
        .py(24.0)
        .gap(8.0)
        .items_center()
        .justify_center();

    if is_scoped_space(s) {
        let show_all_btn = button_with(
            cx,
            "Show all spaces",
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Sm)
                .key("sidebar/session-list/show-all"),
        )
        .on_press(|s: &mut State, tx: &mut Tx| {
            switch_space(s, MAIN_ID, tx);
        });

        container = container
            .child(
                text("No chats in this space")
                    .font(text_xs(weight::MEDIUM))
                    .color(t.fg_secondary),
            )
            .child(
                text("Switch back to see chats from all spaces.")
                    .font(text_px(11.0, 16.0, weight::NORMAL))
                    .color(t.fg_tertiary)
                    .wrap(),
            )
            .child(row().pt(4.0).child(show_all_btn));
    } else {
        container = container.child(
            text("No chats yet")
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_tertiary),
        );
    }

    container
}

/// Render a single flattened [`Row`] inside `El::virtual_rows` (no `Cx` available here).
fn render_row(s: &State, t: Tok, dark: bool, row_item: &Row) -> El {
    match row_item {
        Row::Header { label, .. } => row()
            .w_full()
            .min_w(0.0)
            .h(28.0)
            .px(16.0) // 6px row inset + 10px header padding (SessionList.tsx `px-1.5` + `px-2.5`)
            .pt(8.0)
            .pb(2.0)
            .items_center()
            .child(
                text(label.as_str())
                    .font(text_px(11.0, 16.0, weight::MEDIUM))
                    .color(t.fg_tertiary)
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate(),
            ),
        Row::Project {
            name,
            count,
            running,
            collapsed,
            ..
        } => col()
            .w_full()
            .min_w(0.0)
            .px(6.0)
            .pt(4.0)
            .child(project_header_row(
                s,
                t,
                dark,
                name.as_deref(),
                *count,
                *running,
                *collapsed,
            )),
        Row::Session {
            id,
            in_active,
            lingering,
            ..
        } => col()
            .w_full()
            .min_w(0.0)
            .px(6.0)
            .child(session_item_row(s, t, dark, id, *in_active, *lingering)),
        Row::AgentTree { root_id, .. } => col()
            .w_full()
            .min_w(0.0)
            .px(6.0)
            .child(agent_tree_row(s, t, dark, root_id)),
        Row::ArchivedToggle { count, open, .. } => {
            let label = format!("Archived ({count})");
            let hover_bg = t.sidebar_accent.alpha(if dark { 0.35 } else { 0.45 });
            let chevron = if *open {
                icons::chevron_down(14.0, t.fg_tertiary)
            } else {
                icons::chevron_right(14.0, t.fg_tertiary)
            };

            col().w_full().min_w(0.0).px(6.0).pt(6.0).child(
                row()
                    .key("sidebar/archived-toggle")
                    .role("button")
                    .label(label.clone())
                    .expanded(*open)
                    .w_full()
                    .min_w(0.0)
                    .h(30.0)
                    .px(10.0)
                    .gap(6.0)
                    .items_center()
                    .radius(8.0)
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .press_on_return()
                    .hover_fill(hover_bg)
                    .press_fill(t.sidebar_accent.alpha(0.6))
                    .child(icons::archive(14.0, t.fg_tertiary))
                    .child(
                        text(label)
                            .font(text_xs(weight::SEMIBOLD))
                            .color(t.fg_tertiary)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(chevron)
                    .on_press(|s: &mut State, _tx: &mut Tx| {
                        s.sidebar.list.archived_open = !s.sidebar.list.archived_open;
                        rebuild_rows(s);
                    }),
            )
        }
    }
}

/// Render the virtualized session list (`El::virtual_rows`), loading/error/empty states,
/// and `"N running elsewhere"` banner.
///
/// Note: shared root portals (`project_menu_portal`, `bulk_delete_dialog`) and the pinned
/// `select_bar` footer are mounted once at the sidebar root by `app_sidebar.rs` (avoiding
/// duplicate keys under `strict_keys(true)`).
pub fn session_list(s: &State, cx: &mut Cx<State>) -> El {
    session_list_with_header(s, cx, None)
}

/// Unified `SidebarContent` scroll container holding an optional leading nav/desks block above the
/// `"N running elsewhere"` banner and virtualized session rows (`AppSidebar.tsx:530-642`).
pub(crate) fn session_list_with_header(s: &State, cx: &mut Cx<State>, header: Option<El>) -> El {
    let t = *tok(cx);
    let dark = cx.system_dark();

    let mut scroller = col()
        .key(SESSION_LIST_SCROLL_KEY)
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .on_scroll_offset_state(|s: &mut State, pos: ScrollPos, tx: &mut Tx| {
            // Only record user-driven scrolling; ignore `ScrollSource::Programmatic`
            // (emitted by `restore_scroll_for_space`) and `ScrollSource::None` (initial mount).
            if matches!(
                pos.source,
                ScrollSource::Direct | ScrollSource::Momentum | ScrollSource::EdgeReturn
            ) {
                let y = pos.offset[1].max(0.0);
                let space_id = if s.pickers.active_lens_id.is_empty() {
                    MAIN_ID
                } else {
                    s.pickers.active_lens_id.as_str()
                };
                if let Some(slot) = s.sidebar.list.scroll_by_space.get_mut(space_id) {
                    *slot = y;
                } else {
                    let key = space_id.to_owned();
                    s.sidebar.list.scroll_by_space.insert(key, y);
                }
            }
            tx.live_only();
        });

    if let Some(hdr) = header {
        scroller = scroller.child(hdr);
    }

    if s.sidebar.store.running_elsewhere > 0 {
        scroller = scroller.child(running_elsewhere_banner(
            s,
            cx,
            t,
            s.sidebar.store.running_elsewhere,
        ));
    }

    let row_count = s.sidebar.store.rows.len();
    let body = if s.sidebar.store.loading && row_count == 0 {
        loading_view(t)
    } else if let Some(err) = s.sidebar.store.error.as_deref().filter(|_| row_count == 0) {
        error_view(cx, t, err)
    } else if row_count == 0 {
        empty_view(s, cx, t)
    } else {
        let rows_version = s.sidebar.store.rows_version;
        let active_route_id = match &s.route {
            crate::app::Route::Session(id) => Some(id.as_str()),
            crate::app::Route::NewChat | crate::app::Route::View(_) => None,
        };
        let mut sel_hash = 0u64;
        for id in &s.sidebar.list.selected_ids {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::hash::Hash::hash(id, &mut h);
            sel_hash ^= std::hash::Hasher::finish(&h);
        }
        let v_ver = (
            rows_version,
            s.sidebar.store.activities_version,
            active_route_id,
            dark,
            cx.system_reduced_motion(),
            s.sidebar.list.selected_ids.len(),
            sel_hash,
            s.sidebar.item.editing_id.as_deref(),
            s.sidebar.item.edit_title.text.as_str(),
        );
        col()
            .key("sidebar/session-list-rows")
            .w_full()
            .min_w(0.0)
            .pb(8.0)
            .growth(GrowthSpec::default())
            .virtual_rows::<State>(
                row_count,
                ESTIMATED_ROW_HEIGHT,
                |s: &State, i: usize| {
                    s.sidebar
                        .store
                        .rows
                        .get(i)
                        .map(|r| Cow::Borrowed(row_key(r)))
                        .unwrap_or_else(|| Cow::Owned(format!("sidebar/row/{i}")))
                },
                move |s: &State, i: usize| match s.sidebar.store.rows.get(i) {
                    Some(row_item) => render_row(s, t, dark, row_item),
                    None => el().h(ESTIMATED_ROW_HEIGHT),
                },
            )
            .virtual_rows_version(v_ver)
            .virtual_overscan(0.15, 0.15)
    };

    col()
        .key("sidebar/session-list")
        .w_full()
        .min_w(0.0)
        .grow(1.0)
        .min_h(0.0)
        .child(scroller.child(body))
}

/// Restore the remembered scroll position for `space_id` (or `0.0` when unseen).
pub fn restore_scroll_for_space(s: &mut State, space_id: &str, tx: &mut Tx) {
    let key = if space_id.is_empty() {
        MAIN_ID
    } else {
        space_id
    };
    let saved_y = s
        .sidebar
        .list
        .scroll_by_space
        .get(key)
        .copied()
        .unwrap_or(0.0)
        .max(0.0);
    tx.scroll_to_y(SESSION_LIST_SCROLL_KEY, saved_y);
}

/// Expand the sidebar, unfold any collapsed target project, and scroll `SessionList` to the
/// requested section header (`useSidebarReveal` parity for the collapsed rail's `"Show all N →"`).
pub(crate) fn reveal_section(s: &mut State, target_key: &str, tx: &mut Tx) {
    if let Some(proj) = target_key.strip_prefix("proj:")
        && s.sidebar.list.collapsed_projects.remove(proj)
    {
        rebuild_rows(s);
    }
    crate::sidebar::set_open(s, true);

    if target_key.is_empty() {
        return;
    }

    let idx = s
        .sidebar
        .store
        .rows
        .iter()
        .position(|r| row_key(r) == target_key)
        .or_else(|| {
            if target_key == "proj:" {
                s.sidebar
                    .store
                    .rows
                    .iter()
                    .position(|r| row_key(r).starts_with("hdr:day:"))
            } else {
                None
            }
        });

    if let Some(at) = idx {
        let mut y = 0.0_f32;
        for r in s.sidebar.store.rows.iter().take(at) {
            y += match r {
                Row::Header { .. } => 28.0,
                Row::Project { .. } => 34.0,
                Row::Session {
                    in_active,
                    lingering,
                    ..
                } => {
                    if *in_active || *lingering {
                        56.0
                    } else {
                        ESTIMATED_ROW_HEIGHT
                    }
                }
                Row::AgentTree { .. } => 40.0,
                Row::ArchivedToggle { .. } => 36.0,
            };
        }
        let space_id = current_space_key(s);
        s.sidebar.list.scroll_by_space.insert(space_id, y);
        tx.scroll_to_y(SESSION_LIST_SCROLL_KEY, y);
    }
}
