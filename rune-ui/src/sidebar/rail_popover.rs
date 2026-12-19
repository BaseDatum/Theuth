//! Collapsed rail hover/click popover (`RailPopover`, `PopHeader`, `PopChat`, `PopSubagent`,
//! `PopDesk`, `RailTip`).
//!
//! Ports popover surfaces from `components/sidebar/Rail.tsx`.
//! Owned by the `sidebar-rail` lane.

use std::collections::BTreeSet;
use std::time::Duration;

use rune::{
    Align, Color, Cursor, Cx, El, EscapeBand, PointerPress, ScrollSpec, Side, Tx, col, el, row,
    text,
};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::new_chat::pickers::defaults::{MAIN_ID, is_harness_session};
use crate::new_chat::pickers::harness_glyph::harness_glyph;
use crate::new_chat::pickers::project_style::{color_for, project_icon};
use crate::sidebar::desks;
use crate::sidebar::indicators::{harvest_indicator, pty_icon, pulse_dot, thinking_indicator};
use crate::sidebar::project_header::ProjectMenuTarget;
use crate::sidebar::rail::{
    POPOVER_CAP, RailPopoverKind, RailSectionData, RailSectionItem, RunningSubagent,
    active_desk_agents, active_root_session_id, close_popover, collect_rail_sections,
    current_now_ms, desk_status_color, desk_status_label, in_lens, is_agent_state_live,
    is_desk_working, on_popover_hover_change, pin_open_popover, rail_button_key,
    running_subagents_for,
};
use crate::sidebar::session_item;
use crate::sidebar::session_menu::{self, SessionMenuTarget};
use crate::sidebar::session_tree;
use crate::sidebar::store::LiveActivity;
use crate::sidebar::workspaces;
use crate::theme::{Tok, text_px, text_sm, text_xs, tok, weight};
use crate::ui::{OVERLAY_POPOVERS, PopoverAnchor, apply_shadow_md, popover_transition};
use crate::wire::types::{AgentState, AgentSummary, SessionKind, SessionSummary};

/// Width of the rail section popover surface (points).
const POPOVER_WIDTH: f32 = 272.0;
/// Maximum height of the rail section popover surface (points).
const POPOVER_MAX_HEIGHT: f32 = 420.0;

/// Lightweight hover tooltip (`RailTip`) attached via `.help(...)` on rail buttons when no
/// `RailPopover` is currently open.
pub fn rail_tip(trigger: El, label: impl Into<String>, popover_open: bool) -> El {
    let label = label.into();
    if popover_open || label.is_empty() {
        return trigger;
    }
    trigger.help(label).help_side(Side::Right)
}

/// Single shared `RailPopover` portal mounted by `app_sidebar` beside the collapsed 56 pt rail.
pub fn rail_popover_portal(s: &State, cx: &mut Cx<State>) -> El {
    let host = el().key("sidebar/rail/popover/host").size(0.0, 0.0);
    if s.sidebar.shell.open {
        return host;
    }
    let Some(kind) = s.sidebar.rail.open_popover.clone() else {
        return host;
    };

    let t = *tok(cx);
    let (win_w, win_h) = cx.window_size();
    let max_w = (win_w - 16.0).max(160.0);
    let width = POPOVER_WIDTH.min(max_w);
    let max_h = POPOVER_MAX_HEIGHT.min((win_h - 16.0).max(160.0));
    let scroll_max_h = (max_h - 84.0).max(120.0);

    let anchor = PopoverAnchor::Key(rail_button_key(&kind));
    let PopoverAnchor::Key(anchor_key) = anchor else {
        return host;
    };

    let (a11y_label, body) = match &kind {
        RailPopoverKind::Active
        | RailPopoverKind::Pinned
        | RailPopoverKind::Project(_) => build_section_popover(s, cx, &t, &kind, scroll_max_h),
        RailPopoverKind::RunningElsewhere => {
            build_running_elsewhere_popover(s, &t, scroll_max_h)
        }
        RailPopoverKind::Desk(agent_name) => {
            build_desk_popover(s, &t, agent_name, scroll_max_h)
        }
    };

    let surface = col()
        .key("sidebar/rail/popover/content")
        .role("dialog")
        .label(a11y_label)
        .w(width)
        .max_w(max_w)
        .max_h(max_h)
        .min_h(0.0)
        .padding(6.0)
        .radius(12.0)
        .fill(t.popover)
        .border(1.0, t.border)
        .no_focus_ring()
        .on_hover_change(|s: &mut State, inside: bool, tx: &mut Tx| {
            on_popover_hover_change(s, inside, tx);
        })
        .escape_band(EscapeBand::POPOVER)
        .on_escape(|s: &mut State, tx: &mut Tx| {
            close_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
        })
        .focus_return(anchor_key.clone());

    let surface = apply_shadow_md(surface)
        .transition(popover_transition(Side::Right))
        .anchored_fit(anchor_key.clone(), Side::Right, Align::Start, 10.0)
        .anchored_margin(8.0)
        .anchored_round()
        .child(body);

    let scrim = el()
        .key("sidebar/rail/popover/scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .hover_passes_below()
        .press_focuses_below()
        .wheel_dismiss_below(true)
        .on_background_press(|s: &mut State, tx: &mut Tx| {
            close_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
        })
        .anchored_backdrop(anchor_key)
        .a11y_hidden();

    host.portal(OVERLAY_POPOVERS, scrim)
        .portal(OVERLAY_POPOVERS, surface)
}

// ---------------------------------------------------------------------------
// PopHeader
// ---------------------------------------------------------------------------

struct PopAddAction {
    label: String,
    project: Option<String>,
}

fn pop_header(
    t: &Tok,
    icon: El,
    label: &str,
    count: usize,
    extra: Option<El>,
    add: Option<PopAddAction>,
    menu: Option<El>,
) -> El {
    let mut actions = row().items_center().gap(2.0);
    if let Some(ex) = extra {
        actions = actions.child(ex);
    }
    if let Some(add_action) = add {
        let tip = add_action.label.clone();
        let proj = add_action.project;
        let btn = el()
            .key("sidebar/rail/pop-header/add")
            .role("button")
            .label(tip.clone())
            .focusable(true)
            .press_on_return()
            .size(28.0, 28.0)
            .center()
            .radius(8.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.accent)
            .press_fill(t.accent.alpha(0.85))
            .cursor(Cursor::Pointer)
            .help(tip)
            .help_side(Side::Top)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                close_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                s.pickers.reset_draft(proj.clone());
                if proj.is_none() {
                    s.pickers.project_override = Some(None);
                }
                navigate(s, Route::NewChat, tx);
            })
            .child(icons::plus(16.0, t.fg_secondary));
        actions = actions.child(btn);
    }
    if let Some(m) = menu {
        actions = actions.child(m);
    }

    row()
        .key("sidebar/rail/pop-header")
        .w_full()
        .items_center()
        .gap(8.0)
        .px(8.0)
        .pt(4.0)
        .pb(6.0)
        .mb(4.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(el().size(16.0, 16.0).center().child(icon))
        .child(
            text(label.to_owned())
                .font(text_sm(weight::SEMIBOLD))
                .color(t.popover_foreground)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .help_when_truncated(label.to_owned()),
        )
        .child(
            text(count.to_string())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        )
        .child(actions)
}

// ---------------------------------------------------------------------------
// Active / Pinned / Project / Ungrouped section popover
// ---------------------------------------------------------------------------

fn new_chat_label(project: Option<&str>) -> String {
    match project {
        Some(p) => format!("New chat in \u{201c}{p}\u{201d}"),
        None => "New chat (no project)".to_owned(),
    }
}

fn section_prefix(kind: &RailPopoverKind) -> String {
    match kind {
        RailPopoverKind::Active => "active".to_owned(),
        RailPopoverKind::Pinned => "pinned".to_owned(),
        RailPopoverKind::Project(Some(p)) => format!("proj-{p}"),
        RailPopoverKind::Project(None) => "ungrouped".to_owned(),
        RailPopoverKind::RunningElsewhere => "elsewhere".to_owned(),
        RailPopoverKind::Desk(d) => format!("desk-{d}"),
    }
}

fn build_section_popover(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    kind: &RailPopoverKind,
    scroll_max_h: f32,
) -> (String, El) {
    let (sections, _elsewhere) = collect_rail_sections(s);
    let section: Option<&RailSectionData> = sections.iter().find(|sec| &sec.kind == kind);
    let default_label = match kind {
        RailPopoverKind::Active => "Active".to_owned(),
        RailPopoverKind::Pinned => "Pinned".to_owned(),
        RailPopoverKind::Project(Some(p)) => p.clone(),
        RailPopoverKind::Project(None) => "Ungrouped".to_owned(),
        RailPopoverKind::RunningElsewhere => "Running elsewhere".to_owned(),
        RailPopoverKind::Desk(name) => name.clone(),
    };
    let label = section
        .map(|sec| sec.label.clone())
        .unwrap_or(default_label);
    let items: &[RailSectionItem] = section.map(|sec| sec.items.as_slice()).unwrap_or(&[]);
    let total = items.len();

    let header_icon = match kind {
        RailPopoverKind::Active => {
            let has_live = items.iter().any(|i| !i.lingering);
            if has_live {
                thinking_indicator(16.0, t.status_info_fg)
            } else {
                icons::zap(16.0, t.fg_secondary)
            }
        }
        RailPopoverKind::Pinned => icons::pin(16.0, t.fg_secondary),
        RailPopoverKind::Project(Some(proj)) => project_icon(s, cx, Some(proj.as_str()), 16.0),
        RailPopoverKind::Project(None) => icons::messages_square(16.0, t.fg_secondary),
        RailPopoverKind::RunningElsewhere => icons::globe(16.0, t.status_success_fg),
        RailPopoverKind::Desk(_) => icons::briefcase(16.0, t.fg_secondary),
    };

    let extra = if matches!(kind, RailPopoverKind::Active) {
        Some(
            el().key("sidebar/rail/pop-header/open-space")
                .role("button")
                .label("Open space")
                .focusable(true)
                .press_on_return()
                .h(28.0)
                .px(8.0)
                .center()
                .radius(8.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(t.accent)
                .press_fill(t.accent.alpha(0.85))
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut State, tx: &mut Tx| {
                    let target = workspace_target(s);
                    close_popover(s);
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                    match target {
                        Some(id) => navigate(s, Route::Session(id), tx),
                        None => navigate(s, Route::NewChat, tx),
                    }
                })
                .child(
                    text("Open space")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_secondary),
                ),
        )
    } else {
        None
    };

    let add = match kind {
        RailPopoverKind::Project(proj) => Some(PopAddAction {
            label: new_chat_label(proj.as_deref()),
            project: proj.clone(),
        }),
        _ => None,
    };

    let menu = match kind {
        RailPopoverKind::Project(Some(proj)) => {
            let anchor_key = format!("sidebar/rail/pop-header/proj-menu/{proj}");
            let is_menu_open = s
                .sidebar
                .list
                .project_menu_target
                .as_ref()
                .is_some_and(|tgt| tgt.anchor_key == anchor_key);
            let proj_name = proj.clone();
            let menu_anchor = anchor_key.clone();
            Some(
                el().key(anchor_key)
                    .role("button")
                    .label("Project options")
                    .focusable(true)
                    .press_on_return()
                    .size(28.0, 28.0)
                    .center()
                    .radius(8.0)
                    .fill(if is_menu_open {
                        t.accent
                    } else {
                        Color::TRANSPARENT
                    })
                    .hover_fill(t.accent)
                    .press_fill(t.accent.alpha(0.85))
                    .cursor(Cursor::Pointer)
                    .help("Project options")
                    .help_side(Side::Top)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        pin_open_popover(s);
                        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                        s.sidebar.list.project_menu_target = Some(ProjectMenuTarget {
                            name: proj_name.clone(),
                            anchor_key: menu_anchor.clone(),
                        });
                    })
                    .child(icons::more_horizontal(16.0, t.fg_secondary)),
            )
        }
        _ => None,
    };

    let header = pop_header(t, header_icon, &label, total, extra, add, menu);

    let here_root = active_root_session_id(s);
    let now = current_now_ms(s);
    let prefix = section_prefix(kind);

    let mut list = col()
        .key("sidebar/rail/popover/scroll")
        .w_full()
        .max_h(scroll_max_h)
        .min_h(0.0)
        .gap(1.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if items.is_empty() {
        list = list.child(
            el().key("sidebar/rail/popover/empty")
                .w_full()
                .px(8.0)
                .py(10.0)
                .child(
                    text("No chats in this section")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else {
        for item in items.iter().take(POPOVER_CAP) {
            if let Some(sess) = s
                .sidebar
                .store
                .index
                .get(&item.session_id, &s.sidebar.store.sessions)
            {
                let is_active = here_root.as_deref() == Some(sess.id.as_str());
                let running_subs = running_subagents_for(s, &sess.id);
                list = list.child(pop_chat(
                    s,
                    t,
                    sess,
                    &prefix,
                    item.lingering,
                    is_active,
                    &running_subs,
                    now,
                ));
            }
        }
    }

    let mut body = col()
        .key("sidebar/rail/popover/body")
        .w_full()
        .min_h(0.0)
        .child(header)
        .child(list);

    if total > POPOVER_CAP {
        let reveal_key = match kind {
            RailPopoverKind::Active => "hdr:active".to_owned(),
            RailPopoverKind::Pinned => "hdr:pinned".to_owned(),
            RailPopoverKind::Project(Some(p)) => format!("proj:{p}"),
            RailPopoverKind::Project(None) => "proj:".to_owned(),
            RailPopoverKind::RunningElsewhere | RailPopoverKind::Desk(_) => String::new(),
        };
        body = body.child(show_all_button(t, total, move |s: &mut State, tx: &mut Tx| {
            close_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            crate::sidebar::session_list::reveal_section(s, &reveal_key, tx);
        }));
    }

    (label, body)
}

/// Choose the chat to open from the Active header's `"Open space"` button (`workspaceTarget` in `Rail.tsx`).
fn workspace_target(s: &State) -> Option<String> {
    if let Route::Session(id) = &s.route
        && s.sidebar.store.index.get(id, &s.sidebar.store.sessions).is_some()
    {
        return Some(id.clone());
    }
    let newest = s
        .sidebar
        .store
        .sessions
        .iter()
        .filter(|sess| {
            !sess.archived
                && sess.desk.is_none()
                && s.sidebar.store.index.is_root_chat(&sess.id)
        })
        .fold(None::<&SessionSummary>, |best, sess| match best {
            Some(cur) if cur.updated_at >= sess.updated_at => Some(cur),
            _ => Some(sess),
        });
    newest.map(|sess| s.sidebar.store.index.open_target(&sess.id).to_owned())
}

// ---------------------------------------------------------------------------
// PopChat & PopSubagent
// ---------------------------------------------------------------------------

fn display_session_title(sess: &SessionSummary) -> String {
    let trimmed = sess.title.trim();
    if trimmed.is_empty() {
        "Untitled chat".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn pop_chat_activity_glyph(s: &State, t: &Tok, sess: &SessionSummary) -> Option<El> {
    let activity = s
        .sidebar
        .store
        .activities
        .get(&sess.id)
        .copied()
        .unwrap_or(LiveActivity::Idle);
    match activity {
        LiveActivity::Thinking | LiveActivity::Reasoning => {
            Some(thinking_indicator(14.0, t.status_info_fg))
        }
        LiveActivity::Harvesting => Some(harvest_indicator(14.0, t.status_info_fg)),
        LiveActivity::Tool => Some(icons::wrench(13.0, t.status_success_fg)),
        LiveActivity::Streaming => Some(pulse_dot(6.0, t.status_success_fg)),
        LiveActivity::Waiting => Some(pulse_dot(6.0, t.status_warning_fg)),
        LiveActivity::Idle if sess.running => Some(thinking_indicator(14.0, t.status_info_fg)),
        LiveActivity::Idle => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn pop_chat(
    s: &State,
    t: &Tok,
    sess: &SessionSummary,
    prefix: &str,
    lingering: bool,
    is_active: bool,
    running_subs: &[RunningSubagent],
    now_ms: u64,
) -> El {
    let title = display_session_title(sess);
    if s.sidebar.item.editing_id.as_deref() == Some(sess.id.as_str()) {
        let dark = t.background.r < 0.5;
        let input = session_item::session_edit(s, *t, dark, &sess.id);
        return row()
            .key(format!("sidebar/rail/pop-row/{prefix}/{}", sess.id))
            .w_full()
            .min_w(0.0)
            .px(4.0)
            .py(1.0)
            .items_center()
            .child(input);
    }

    let is_unread = s.sidebar.store.unread.contains(&sess.id);
    let expanded = s.sidebar.rail.expanded_subagents.contains(&sess.id);
    let menu_anchor_key = format!("sidebar/rail/pop-menu/{prefix}/{}", sess.id);
    let menu_open = s
        .sidebar
        .menu
        .open_target
        .as_ref()
        .is_some_and(|tgt| tgt.anchor_key == menu_anchor_key);

    let title_weight = if is_active || is_unread {
        weight::MEDIUM
    } else {
        weight::NORMAL
    };
    let title_color = if is_active {
        t.foreground
    } else {
        t.fg_secondary
    };

    let nav_id = sess.id.clone();
    let ctx_id = sess.id.clone();
    let ctx_anchor = menu_anchor_key.clone();

    let mut main_btn = row()
        .key(format!("sidebar/rail/pop-chat/{prefix}/{}", sess.id))
        .role("button")
        .label(title.clone())
        .focusable(true)
        .press_on_return()
        .grow(1.0)
        .min_w(0.0)
        .h(34.0)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .radius(8.0)
        .fill(if is_active {
            t.accent.alpha(0.55)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .press_fill(t.accent.alpha(0.85))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let target = s.sidebar.store.index.open_target(&nav_id).to_owned();
            close_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            navigate(s, Route::Session(target), tx);
        })
        .on_secondary_press(move |s: &mut State, p: PointerPress, tx: &mut Tx| {
            pin_open_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            session_menu::open_session_menu(
                s,
                SessionMenuTarget {
                    session_id: ctx_id.clone(),
                    anchor_key: ctx_anchor.clone(),
                    pointer_rect: Some([p.x, p.y, 1.0, 1.0]),
                },
            );
        });

    if sess.pinned {
        main_btn = main_btn.child(icons::pin(13.0, t.fg_tertiary.alpha(0.7)));
    }
    if is_harness_session(sess.agent.as_deref()) {
        main_btn = main_btn.child(harness_glyph(sess.agent.as_deref(), 14.0, t.fg_tertiary));
    }
    if let Some(act_glyph) = pop_chat_activity_glyph(s, t, sess) {
        main_btn = main_btn.child(act_glyph);
    }
    if let Some(pending) = s.sidebar.store.pending.get(&sess.id) {
        if pending.jobs > 0 {
            main_btn = main_btn.child(icons::cog(12.0, t.status_success_fg));
        }
        if pending.ptys > 0 {
            main_btn = main_btn.child(pty_icon(true, 12.0, t.status_success_fg));
        }
        if pending.reminders > 0 {
            main_btn = main_btn.child(icons::timer(12.0, t.status_warning_fg));
        }
    }
    if is_unread {
        main_btn = main_btn.child(
            el().size(6.0, 6.0)
                .radius(9999.0)
                .fill(t.fg_accent)
                .a11y_hidden(),
        );
    }

    main_btn = main_btn.child(
        text(title.clone())
            .font(text_px(13.0, 18.0, title_weight))
            .color(title_color)
            .grow(1.0)
            .min_w(0.0)
            .truncate()
            .help_when_truncated(title),
    );

    if let Some(machine) = session_tree::row_machine_name(sess, s.pickers.mesh.as_ref()) {
        main_btn = main_btn.child(machine_chip(t, &machine));
    }

    let ago_str = format_short_ago(&sess.updated_at, now_ms);
    if !ago_str.is_empty() {
        main_btn = main_btn.child(
            text(ago_str)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    let mut row_el = row()
        .key(format!("sidebar/rail/pop-row/{prefix}/{}", sess.id))
        .w_full()
        .items_center()
        .gap(2.0)
        .radius(8.0)
        .hover_group()
        .child(main_btn);

    if lingering {
        row_el = row_el.opacity(0.70);
    }

    // Running subagents disclosure toggle (when not already expanded as active chat).
    if !is_active && !running_subs.is_empty() {
        let sub_count = running_subs.len();
        let sub_label = format!(
            "{sub_count} subagent{} running",
            if sub_count == 1 { "" } else { "s" }
        );
        let toggle_id = sess.id.clone();
        let chev = if expanded {
            icons::chevron_down(12.0, t.status_success_fg)
        } else {
            icons::chevron_right(12.0, t.status_success_fg)
        };
        let sub_btn = row()
            .key(format!("sidebar/rail/pop-sub-toggle/{prefix}/{}", sess.id))
            .role("button")
            .label(sub_label.clone())
            .expanded(expanded)
            .focusable(true)
            .press_on_return()
            .h(24.0)
            .px(4.0)
            .gap(2.0)
            .items_center()
            .radius(6.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.accent)
            .press_fill(t.accent.alpha(0.85))
            .cursor(Cursor::Pointer)
            .help(sub_label)
            .help_side(Side::Top)
            .on_press(move |s: &mut State, tx: &mut Tx| {
                pin_open_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                if !s.sidebar.rail.expanded_subagents.remove(&toggle_id) {
                    s.sidebar.rail.expanded_subagents.insert(toggle_id.clone());
                }
            })
            .child(icons::network(11.0, t.status_success_fg))
            .child(
                text(sub_count.to_string())
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.status_success_fg),
            )
            .child(chev);
        row_el = row_el.child(sub_btn);
    }

    // Hover-revealed `⋯` SessionMenu button (forced visible while its menu is open).
    let menu_sess_id = sess.id.clone();
    let menu_target_anchor = menu_anchor_key.clone();
    let mut more_btn = el()
        .key(menu_anchor_key)
        .role("button")
        .label("Chat options")
        .focusable(true)
        .press_on_return()
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .fill(if menu_open {
            t.accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent)
        .press_fill(t.accent.alpha(0.85))
        .cursor(Cursor::Pointer)
        .help("Chat options")
        .help_side(Side::Top)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            pin_open_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            session_menu::open_session_menu(
                s,
                SessionMenuTarget {
                    session_id: menu_sess_id.clone(),
                    anchor_key: menu_target_anchor.clone(),
                    pointer_rect: None,
                },
            );
        })
        .child(icons::more_horizontal(14.0, t.fg_secondary));

    more_btn = if menu_open {
        more_btn.opacity(1.0)
    } else {
        more_btn.group_opacity(0.0, 1.0)
    };
    row_el = row_el.child(more_btn);

    let show_subs = (is_active || expanded) && !running_subs.is_empty();
    if !show_subs {
        return row_el;
    }

    let mut group = col()
        .key(format!("sidebar/rail/pop-group/{prefix}/{}", sess.id))
        .w_full()
        .gap(1.0)
        .child(row_el);

    for sub in running_subs {
        let sub_sess = s
            .sidebar
            .store
            .index
            .get(&sub.id, &s.sidebar.store.sessions)
            .unwrap_or(sess);
        group = group.child(pop_subagent(s, t, prefix, &sess.id, sub, sub_sess));
    }

    group
}

fn pop_subagent(
    s: &State,
    t: &Tok,
    prefix: &str,
    parent_id: &str,
    sub: &RunningSubagent,
    row_sess: &SessionSummary,
) -> El {
    let dot = match &sub.state {
        AgentState::Running => pulse_dot(6.0, t.status_success_fg),
        AgentState::Awaiting { .. } | AgentState::Approval { .. } => {
            el().size(6.0, 6.0).radius(9999.0).fill(t.status_warning_fg)
        }
        AgentState::Error => el().size(6.0, 6.0).radius(9999.0).fill(t.status_danger_fg),
        AgentState::Idle | AgentState::Cancelled => {
            el().size(6.0, 6.0).radius(9999.0).fill(t.fg_tertiary)
        }
    };

    let nav_id = sub.id.clone();
    let mut item = row()
        .key(format!("sidebar/rail/pop-sub/{prefix}/{parent_id}/{}", sub.id))
        .role("button")
        .label(sub.name.clone())
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(28.0)
        .pl(24.0)
        .pr(8.0)
        .gap(8.0)
        .items_center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.accent.alpha(0.85))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let target = s.sidebar.store.index.open_target(&nav_id).to_owned();
            close_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            navigate(s, Route::Session(target), tx);
        })
        .child(dot)
        .child(
            text(sub.name.clone())
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .help_when_truncated(sub.name.clone()),
        );

    if let Some(machine) = session_tree::row_machine_name(row_sess, s.pickers.mesh.as_ref()) {
        item = item.child(machine_chip(t, &machine));
    }

    item
}

fn machine_chip(t: &Tok, name: &str) -> El {
    el().px(4.0)
        .py(1.0)
        .max_w(72.0)
        .radius(4.0)
        .fill(t.muted.alpha(0.6))
        .child(
            text(name.to_owned())
                .font(text_px(10.0, 12.0, weight::MEDIUM))
                .color(t.fg_tertiary)
                .truncate(),
        )
}

// ---------------------------------------------------------------------------
// RunningElsewhere popover
// ---------------------------------------------------------------------------

/// Active root sessions running outside the active Space lens (`runningOutsideLens` in `SessionList.tsx`).
pub(crate) fn running_elsewhere_sessions(s: &State) -> Vec<&SessionSummary> {
    let active_lens = workspaces::active_lens(s);

    let mut items: Vec<&SessionSummary> =
        if active_lens.id == MAIN_ID || active_lens.projects.is_none() {
            Vec::new()
        } else {
            s.sidebar
                .store
                .active_roots
                .iter()
                .filter_map(|id| s.sidebar.store.index.get(id, &s.sidebar.store.sessions))
                .filter(|sess| {
                    !sess.archived
                        && sess.desk.is_none()
                        && s.sidebar.store.index.is_root_chat(&sess.id)
                        && !in_lens(&active_lens, sess.project.as_deref())
                })
                .collect()
        };
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    items
}

fn build_running_elsewhere_popover(s: &State, t: &Tok, scroll_max_h: f32) -> (String, El) {
    let items = running_elsewhere_sessions(s);

    let count = items.len().max(s.sidebar.store.running_elsewhere);
    let label = format!("{count} running elsewhere");
    let header = pop_header(
        t,
        icons::globe(16.0, t.status_success_fg),
        &label,
        count,
        None,
        None,
        None,
    );

    let mut list = col()
        .key("sidebar/rail/popover/elsewhere-scroll")
        .w_full()
        .max_h(scroll_max_h)
        .min_h(0.0)
        .gap(1.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if items.is_empty() {
        list = list.child(
            el().key("sidebar/rail/popover/elsewhere-empty")
                .w_full()
                .px(8.0)
                .py(10.0)
                .child(
                    text("Switch to Main space to view all running chats.")
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap(),
                ),
        );
    } else {
        for sess in items.iter().take(POPOVER_CAP) {
            let title = display_session_title(sess);
            let proj_label = sess.project.as_deref().unwrap_or("Unfiled").to_owned();
            let proj_color = sess
                .project
                .as_deref()
                .and_then(|p| s.pickers.project_styles.get(p))
                .and_then(|st| st.color.as_deref())
                .map(|c| color_for(Some(c), t))
                .unwrap_or(t.fg_tertiary);
            let nav_id = sess.id.clone();
            let nav_proj = sess.project.clone();

            list = list.child(
                row()
                    .key(format!("sidebar/rail/elsewhere/{}", sess.id))
                    .role("button")
                    .label(title.clone())
                    .focusable(true)
                    .press_on_return()
                    .w_full()
                    .h(32.0)
                    .px(8.0)
                    .gap(8.0)
                    .items_center()
                    .radius(6.0)
                    .fill(Color::TRANSPARENT)
                    .hover_fill(t.accent)
                    .press_fill(t.accent.alpha(0.85))
                    .cursor(Cursor::Pointer)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        open_session_across_lenses(s, nav_id.clone(), nav_proj.clone(), tx);
                    })
                    .child(pulse_dot(6.0, t.status_success_fg))
                    .child(
                        text(title.clone())
                            .font(text_xs(weight::NORMAL))
                            .color(t.foreground)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate()
                            .help_when_truncated(title),
                    )
                    .child(
                        text(proj_label)
                            .font(text_px(10.0, 14.0, weight::NORMAL))
                            .color(proj_color),
                    ),
            );
        }
    }

    let mut body = col()
        .key("sidebar/rail/popover/elsewhere-body")
        .w_full()
        .min_h(0.0)
        .child(header)
        .child(list);

    if items.len() > POPOVER_CAP || items.is_empty() {
        body = body.child(show_all_button(t, count, |s: &mut State, tx: &mut Tx| {
            close_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            workspaces::switch_space(s, MAIN_ID, tx);
            crate::sidebar::set_open(s, true);
            if !rune::is_headless()
                && (s.sidebar.shell.target_width() - s.sidebar.shell.display_width).abs() >= 0.5
            {
                tx.wake_after_key(crate::bg::wake_keys::SIDEBAR_WIDTH, Duration::from_millis(16));
            }
        }));
    }

    (label, body)
}

/// Switch Space if needed (`decideCrossSpaceOpen` in `lib/cross-space.ts`) and open `sess_id`.
pub(crate) fn open_session_across_lenses(
    s: &mut State,
    sess_id: String,
    project: Option<String>,
    tx: &mut Tx,
) {
    let active = workspaces::active_lens(s);
    if active.id != MAIN_ID && !in_lens(&active, project.as_deref()) {
        let matching: Vec<String> = project
            .as_deref()
            .map(|p| {
                s.pickers
                    .lenses
                    .iter()
                    .filter(|l| !l.archived && l.id != MAIN_ID && in_lens(l, Some(p)))
                    .map(|l| l.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let target_space = if matching.len() == 1 {
            matching[0].clone()
        } else {
            MAIN_ID.to_owned()
        };
        workspaces::switch_space(s, &target_space, tx);
    }
    let target = s.sidebar.store.index.open_target(&sess_id).to_owned();
    close_popover(s);
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
    navigate(s, Route::Session(target), tx);
}

// ---------------------------------------------------------------------------
// PopDesk popover (roster agent header + desk stream rows + "Open desk")
// ---------------------------------------------------------------------------

struct DeskStreamRow {
    id: String,
    label: String,
    stream_tag: Option<String>,
    running: bool,
    updated_at: String,
}

fn collect_desk_streams(s: &State, desk_id: &str) -> Vec<DeskStreamRow> {
    let mut seen = BTreeSet::new();
    let mut rows = Vec::new();

    // 1. Streams / child sessions from `s.sidebar.store.sessions`.
    let sub_ids: BTreeSet<&str> = s
        .sidebar
        .store
        .index
        .subtree(desk_id)
        .iter()
        .map(String::as_str)
        .collect();

    for sess in &s.sidebar.store.sessions {
        if sess.id == desk_id {
            continue;
        }
        let is_stream = sess.stream_of.as_deref() == Some(desk_id)
            || (sess.kind == SessionKind::Stream && sess.parent.as_deref() == Some(desk_id));
        let is_sub = sub_ids.contains(sess.id.as_str());
        if !is_stream && !is_sub {
            continue;
        }
        if sess.archived && !is_stream {
            continue;
        }
        if !seen.insert(sess.id.clone()) {
            continue;
        }
        let running = session_tree::is_session_running(
            sess,
            &s.sidebar.store.activities,
            &s.sidebar.store.pending,
        );
        let stream_tag = if is_stream {
            sess.name.clone().filter(|n| !n.trim().is_empty())
        } else {
            None
        };
        let label = if !sess.title.trim().is_empty() {
            sess.title.trim().to_owned()
        } else if let Some(name) = sess.name.as_deref().filter(|n| !n.trim().is_empty()) {
            name.to_owned()
        } else {
            "Desk stream".to_owned()
        };
        rows.push(DeskStreamRow {
            id: sess.id.clone(),
            label,
            stream_tag,
            running,
            updated_at: sess.updated_at.clone(),
        });
    }

    // 2. Any live `AgentInfo` children cached in `s.sidebar.tree.agents_by_root`.
    if let Some(agents) = s.sidebar.tree.agents_by_root.get(desk_id) {
        for a in agents {
            if !seen.insert(a.id.clone()) {
                continue;
            }
            let stream_tag = (a.kind == SessionKind::Stream && !a.name.trim().is_empty())
                .then(|| a.name.clone());
            rows.push(DeskStreamRow {
                id: a.id.clone(),
                label: if a.name.trim().is_empty() {
                    a.id.clone()
                } else {
                    a.name.clone()
                },
                stream_tag,
                running: is_agent_state_live(&a.state),
                updated_at: a
                    .started_at
                    .clone()
                    .or_else(|| a.finished_at.clone())
                    .unwrap_or_default(),
            });
        }
    }

    // Sort live rows first, then newest updated_at first.
    rows.sort_by(|a, b| {
        b.running
            .cmp(&a.running)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    rows
}

fn build_desk_popover(
    s: &State,
    t: &Tok,
    agent_name: &str,
    scroll_max_h: f32,
) -> (String, El) {
    let agent: Option<&AgentSummary> = active_desk_agents(&s.sidebar.desks.agents)
        .into_iter()
        .find(|a| a.file.name == agent_name)
        .or_else(|| {
            s.sidebar
                .desks
                .agents
                .iter()
                .find(|a| a.file.name == agent_name)
        });

    let display_name = agent
        .map(|a| {
            if a.file.title.trim().is_empty() {
                a.file.name.clone()
            } else {
                a.file.title.clone()
            }
        })
        .unwrap_or_else(|| agent_name.to_owned());

    let (status_word, status_color, is_working, desk_id, open_tasks) = match agent {
        Some(a) => (
            desk_status_label(s, a),
            desk_status_color(t, s, a),
            is_desk_working(s, a),
            a.desk.as_deref(),
            a.open_tasks,
        ),
        None => ("idle", t.fg_tertiary, false, None, 0),
    };

    let streams = desk_id
        .map(|id| collect_desk_streams(s, id))
        .unwrap_or_default();
    let total_streams = streams.len();
    let now = current_now_ms(s);
    let is_opening = s.sidebar.desks.opening_agent.as_deref() == Some(agent_name);

    let status_pill = row()
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(2.0)
        .radius(9999.0)
        .fill(t.muted.alpha(0.55))
        .child(if is_working {
            pulse_dot(6.0, status_color)
        } else {
            el().size(6.0, 6.0).radius(9999.0).fill(status_color)
        })
        .child(
            text(status_word)
                .font(text_px(10.0, 12.0, weight::MEDIUM))
                .color(if is_working {
                    t.status_success_fg
                } else {
                    t.fg_secondary
                }),
        );

    let header = pop_header(
        t,
        icons::briefcase(16.0, status_color),
        &display_name,
        total_streams,
        Some(status_pill),
        None,
        None,
    );

    let mut list = col()
        .key("sidebar/rail/popover/desk-scroll")
        .w_full()
        .max_h(scroll_max_h)
        .min_h(0.0)
        .gap(1.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if open_tasks > 0 {
        list = list.child(
            row()
                .key("sidebar/rail/popover/desk-tasks")
                .w_full()
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .items_center()
                .child(
                    text(format!(
                        "{open_tasks} open task{}",
                        if open_tasks == 1 { "" } else { "s" }
                    ))
                    .font(text_px(11.0, 14.0, weight::NORMAL))
                    .color(t.fg_tertiary),
                ),
        );
    }

    if streams.is_empty() {
        let empty_msg = if desk_id.is_some() {
            "No active streams"
        } else {
            "Desk not opened yet"
        };
        list = list.child(
            el().key("sidebar/rail/popover/desk-empty")
                .w_full()
                .px(8.0)
                .py(8.0)
                .child(
                    text(empty_msg)
                        .font(text_xs(weight::NORMAL))
                        .color(t.fg_tertiary),
                ),
        );
    } else {
        let active_route_id = match &s.route {
            Route::Session(id) => Some(id.as_str()),
            Route::NewChat | Route::View(_) => None,
        };
        for st in streams.iter().take(POPOVER_CAP) {
            let is_active = active_route_id == Some(st.id.as_str());
            let nav_id = st.id.clone();
            let dot = if st.running {
                pulse_dot(6.0, t.status_success_fg)
            } else {
                el().size(6.0, 6.0)
                    .radius(9999.0)
                    .fill(t.fg_tertiary.alpha(0.5))
            };
            let mut st_row = row()
                .key(format!("sidebar/rail/desk-stream/{agent_name}/{}", st.id))
                .role("button")
                .label(st.label.clone())
                .focusable(true)
                .press_on_return()
                .w_full()
                .h(32.0)
                .px(8.0)
                .gap(6.0)
                .items_center()
                .radius(6.0)
                .fill(if is_active {
                    t.accent.alpha(0.55)
                } else {
                    Color::TRANSPARENT
                })
                .hover_fill(t.accent)
                .press_fill(t.accent.alpha(0.85))
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    let target = s.sidebar.store.index.open_target(&nav_id).to_owned();
                    close_popover(s);
                    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                    navigate(s, Route::Session(target), tx);
                })
                .child(dot);

            if let Some(tag) = &st.stream_tag {
                st_row = st_row.child(
                    el().px(4.0)
                        .py(1.0)
                        .radius(4.0)
                        .fill(t.muted.alpha(0.65))
                        .child(
                            text(tag.clone())
                                .font(text_px(10.0, 12.0, weight::MEDIUM))
                                .color(t.fg_tertiary),
                        ),
                );
            }

            st_row = st_row.child(
                text(st.label.clone())
                    .font(text_px(
                        13.0,
                        18.0,
                        if is_active {
                            weight::MEDIUM
                        } else {
                            weight::NORMAL
                        },
                    ))
                    .color(if is_active {
                        t.foreground
                    } else {
                        t.fg_secondary
                    })
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate()
                    .help_when_truncated(st.label.clone()),
            );

            let ago_str = format_short_ago(&st.updated_at, now);
            if !ago_str.is_empty() {
                st_row = st_row.child(
                    text(ago_str)
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary),
                );
            }

            list = list.child(st_row);
        }
    }

    let open_name = agent_name.to_owned();
    let mut open_btn = row()
        .key(format!("sidebar/rail/desk-open/{agent_name}"))
        .role("button")
        .label(format!("Open {display_name} desk"))
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(32.0)
        .px(8.0)
        .mt(4.0)
        .gap(6.0)
        .items_center()
        .radius(6.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.accent.alpha(0.85))
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            close_popover(s);
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            desks::open_desk(s, open_name.clone(), tx);
        })
        .child(icons::arrow_right(14.0, t.fg_secondary))
        .child(
            text(if is_opening {
                "Opening desk\u{2026}"
            } else {
                "Open desk"
            })
            .font(text_xs(weight::MEDIUM))
            .color(t.foreground),
        );

    if is_opening {
        open_btn = open_btn.disabled(true).opacity(0.6);
    }

    let mut body = col()
        .key("sidebar/rail/popover/desk-body")
        .w_full()
        .min_h(0.0)
        .child(header)
        .child(list);

    if total_streams > POPOVER_CAP {
        body = body.child(show_all_button(
            t,
            total_streams,
            |s: &mut State, tx: &mut Tx| {
                close_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                crate::sidebar::set_open(s, true);
                if !rune::is_headless()
                    && (s.sidebar.shell.target_width() - s.sidebar.shell.display_width).abs() >= 0.5
                {
                    tx.wake_after_key(
                        crate::bg::wake_keys::SIDEBAR_WIDTH,
                        Duration::from_millis(16),
                    );
                }
            },
        ));
    }

    body = body.child(open_btn);

    (display_name, body)
}

// ---------------------------------------------------------------------------
// ShowAll footer
// ---------------------------------------------------------------------------

fn show_all_button(
    t: &Tok,
    count: usize,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let label = format!("Show all {count} \u{2192}");
    row()
        .key("sidebar/rail/popover/show-all")
        .role("button")
        .label(label.clone())
        .focusable(true)
        .press_on_return()
        .w_full()
        .h(28.0)
        .px(8.0)
        .mt(2.0)
        .items_center()
        .radius(6.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(t.accent)
        .press_fill(t.accent.alpha(0.85))
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(
            text(label)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        )
}

// ---------------------------------------------------------------------------
// Compact relative time (`3s`, `12m`, `2h`, `5d`, matching `AgentTree.tsx` `ago`)
// ---------------------------------------------------------------------------

fn format_short_ago(iso: &str, now_ms: u64) -> String {
    let Some(ms) = parse_rfc3339_ms(iso) else {
        return String::new();
    };
    let secs = now_ms.saturating_sub(ms) / 1_000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3_600)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Pure-Rust RFC 3339 timestamp parser (`YYYY-MM-DD[T ]HH:MM:SS[.fff][Z|±HH:MM]`) -> Unix ms.
fn parse_rfc3339_ms(s: &str) -> Option<u64> {
    let b = s.trim().as_bytes();
    if b.len() < 19 {
        return None;
    }
    let parse_u32 = |range: std::ops::Range<usize>| -> Option<u32> {
        std::str::from_utf8(b.get(range)?).ok()?.parse::<u32>().ok()
    };
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year = parse_u32(0..4)? as i64;
    let month = parse_u32(5..7)?;
    let day = parse_u32(8..10)?;
    let hour = parse_u32(11..13)? as i64;
    let min = parse_u32(14..16)? as i64;
    let sec = parse_u32(17..19)? as i64;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let mut idx = 19usize;
    let mut millis: i64 = 0;
    if idx < b.len() && b[idx] == b'.' {
        idx += 1;
        let frac_start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        let digits = &b[frac_start..idx];
        let mut weight = 100i64;
        for &d in digits.iter().take(3) {
            millis += i64::from(d - b'0') * weight;
            weight /= 10;
        }
    }

    let mut tz_offset_secs: i64 = 0;
    if idx < b.len() {
        match b[idx] {
            b'Z' | b'z' => {}
            b'+' | b'-' => {
                let sign = if b[idx] == b'+' { 1i64 } else { -1i64 };
                idx += 1;
                if idx + 2 <= b.len() {
                    let oh = std::str::from_utf8(&b[idx..idx + 2])
                        .ok()?
                        .parse::<i64>()
                        .ok()?;
                    idx += 2;
                    if idx < b.len() && b[idx] == b':' {
                        idx += 1;
                    }
                    let om = if idx + 2 <= b.len() {
                        std::str::from_utf8(&b[idx..idx + 2])
                            .ok()?
                            .parse::<i64>()
                            .ok()?
                    } else {
                        0
                    };
                    tz_offset_secs = sign * (oh * 3600 + om * 60);
                }
            }
            _ => {}
        }
    }

    let days = days_from_civil(year, month, day);
    let total_secs = days * 86_400 + hour * 3_600 + min * 60 + sec - tz_offset_secs;
    let total_ms = total_secs * 1_000 + millis;
    u64::try_from(total_ms).ok()
}

/// Howard Hinnant's civil-to-Unix-day conversion (inverse of `money::civil_from_days`).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + u64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}
