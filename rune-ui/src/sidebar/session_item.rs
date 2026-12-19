//! `SessionItem` row rendering (1-row & 2-row), activity/pending/subagent badges,
//! machine chips, hover actions, multi-select, and inline `SessionEdit` rename input.
//!
//! Ports `crates/desktop/ui/src/components/sidebar/SessionItem.tsx`
//! (excluding `SessionMenu`, `ProjectItems`, `SpaceItems`, and `Delete` dialog, owned by `sidebar-menu`).
//! Owned by the `sidebar-item` lane.

use std::collections::BTreeSet;

use rune::{
    Align, Color, Cursor, El, Key, KeyEvent, Mods, PointerPress, TextEdit, Tx, col, el, row, text,
    text_input,
};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::new_chat::pickers::harness_glyph::harness_glyph;
use crate::new_chat::pickers::is_harness_session;
use crate::sidebar::agent_tree::toggle_tree;
use crate::sidebar::chrome::sidebar_popout_button;
use crate::sidebar::indicators::{harvest_indicator, pty_icon, pulse_dot, thinking_indicator};
use crate::sidebar::selection::next_selection;
use crate::sidebar::session_menu::{SessionMenuTarget, close_session_menu, open_session_menu};
use crate::sidebar::session_meta_chips::{
    format_relative_last_active, parse_iso_ms, session_meta_chips,
};
use crate::sidebar::session_tree::{Row, is_session_running, open_target, row_machine_name};
use crate::sidebar::store::{LiveActivity, PendingCounts, refresh_sessions};
use crate::theme::{Tok, font, text_px, text_sm, weight};
use crate::ui::{control_ring_color, shadow_xs};
use crate::wire::methods::RenameSession;
use crate::wire::types::{MemoryMode, ObservedState, SessionKind, SessionSummary};

/// State owned by the `sidebar-item` lane (`State::sidebar.item`).
#[derive(Default)]
pub struct ItemState {
    /// Session id currently undergoing inline title rename (`SessionEdit`).
    pub editing_id: Option<String>,
    pub edit_title: TextEdit,
    /// Title snapshot when rename began, so committing an unchanged title cancels cleanly.
    original_title: String,
}

/// Element key for the inline rename `text_input` of `session_id`.
pub(crate) fn rename_input_key(session_id: &str) -> String {
    format!("sidebar/rename/{session_id}")
}

/// Section-scoped row key so a session appearing in both `Active` and its project/date bucket
/// always receives distinct keys under `.strict_keys(true)`.
fn row_key_for(session_id: &str, in_active: bool) -> String {
    if in_active {
        format!("active:{session_id}")
    } else {
        format!("sess:{session_id}")
    }
}

/// Begin inline rename for `session_id`, seeding `edit_title` and focusing the input.
pub fn start_rename(s: &mut State, session_id: &str, current_title: &str, tx: &mut Tx) {
    close_session_menu(s);
    let initial = current_title.trim();
    s.sidebar.item.editing_id = Some(session_id.to_owned());
    s.sidebar.item.original_title = initial.to_owned();
    s.sidebar.item.edit_title.replace_text(initial);
    let len = initial.len();
    s.sidebar.item.edit_title.set_selection(0, len);
    tx.focus_when_shown(rename_input_key(session_id), true);
}

/// Commit the active inline rename via `methods::RenameSession` and exit edit mode.
pub fn commit_rename(s: &mut State, _tx: &mut Tx) {
    let Some(id) = s.sidebar.item.editing_id.take() else {
        return;
    };
    let next = s.sidebar.item.edit_title.text.trim().to_owned();
    let prev = std::mem::take(&mut s.sidebar.item.original_title);
    s.sidebar.item.edit_title.replace_text("");

    if next.is_empty() || next == prev.trim() {
        return;
    }

    // Optimistically patch the cached session title so the row updates immediately.
    let mut rollback_title: Option<String> = None;
    if let Some(sess) = s.sidebar.store.sessions.iter_mut().find(|x| x.id == id) {
        rollback_title = Some(sess.title.clone());
        sess.title = next.clone();
        s.sidebar.store.rows_version = s.sidebar.store.rows_version.wrapping_add(1);
    }

    let id_for_cb = id.clone();
    s.rpc
        .call::<RenameSession>((id, next), move |s, res, _tx| match res {
            Ok(()) => refresh_sessions(s),
            Err(err) => {
                if let Some(old) = rollback_title.as_ref()
                    && let Some(sess) = s
                        .sidebar
                        .store
                        .sessions
                        .iter_mut()
                        .find(|x| x.id == id_for_cb)
                {
                    sess.title = old.clone();
                    s.sidebar.store.rows_version = s.sidebar.store.rows_version.wrapping_add(1);
                }
                s.new_chat.status_notice = Some(format!("Rename failed: {err}"));
            }
        });
}

/// Cancel the active inline rename without saving.
pub fn cancel_rename(s: &mut State) {
    s.sidebar.item.editing_id = None;
    s.sidebar.item.original_title.clear();
    s.sidebar.item.edit_title.replace_text("");
}

/// Clean a session's display title matching `useRowTitle` / `chatName` / `parseNote` /
/// `parseSpoken` / `previewText` in `SessionItem.tsx`.
fn display_title(sess: &SessionSummary, now_ms: u64) -> String {
    let raw = sess.title.trim();
    let cleaned = if raw.is_empty() {
        fallback_chat_name(&sess.created_at, now_ms)
    } else {
        extract_preview_title(raw)
    };
    if cleaned.is_empty() {
        fallback_chat_name(&sess.created_at, now_ms)
    } else {
        cleaned
    }
}

fn fallback_chat_name(created_at: &str, now_ms: u64) -> String {
    if let Some(ts) = parse_iso_ms(created_at) {
        let label = format_relative_last_active(ts, now_ms);
        if !label.is_empty() {
            return format!("Chat · {label}");
        }
    }
    "Untitled chat".to_owned()
}

/// Strip voice-note, spoken-transcript, or channel-origin markers and collapse whitespace.
fn extract_preview_title(raw: &str) -> String {
    let trimmed = raw.trim();

    // `[Voice note ...]\n<body>` or `[Spoken ...]\n<text>` or `[Slack/Telegram/Signal/WhatsApp ...]\n<body>`
    let body = if let Some(rest) = strip_bracket_header(trimmed) {
        rest
    } else {
        trimmed
    };

    // Collapse internal whitespace/newlines into single spaces.
    let mut out = String::with_capacity(body.len());
    let mut prev_space = false;
    for ch in body.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim_end().to_owned()
}

fn strip_bracket_header(s: &str) -> Option<&str> {
    if !s.starts_with('[') {
        return None;
    }
    let close = s.find(']')?;
    let header = &s[1..close];
    let lower = header.to_ascii_lowercase();
    let is_marker = lower.starts_with("voice note")
        || lower.starts_with("spoken")
        || lower.starts_with("slack")
        || lower.starts_with("telegram")
        || lower.starts_with("signal")
        || lower.starts_with("whatsapp")
        || lower.starts_with("email");
    if !is_marker {
        return None;
    }
    let rest = s[close + 1..].trim();
    if rest.is_empty() { None } else { Some(rest) }
}

/// Ordered deduplicated session ids from the flattened sidebar row model for range selection.
fn ordered_session_ids(s: &State) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for row in &s.sidebar.store.rows {
        if let Row::Session { id, .. } = row
            && seen.insert(id.as_str())
        {
            out.push(id.clone());
        }
    }
    out
}

/// Apply multi-selection math via `selection::next_selection` and persist to `s.sidebar.list`.
fn apply_selection(s: &mut State, clicked_id: &str, shift: bool, meta: bool) {
    let ordered = ordered_session_ids(s);
    let anchor = s.sidebar.list.anchor_id.clone();
    let (next_ids, next_anchor) = next_selection(
        &s.sidebar.list.selected_ids,
        anchor.as_deref(),
        clicked_id,
        &ordered,
        shift,
        meta,
    );
    s.sidebar.list.selected_ids = next_ids;
    s.sidebar.list.anchor_id = next_anchor;
}

/// Collect non-archived, non-advisor descendant summary counts for `root_id`.
struct SubagentCounts {
    total: usize,
    running: usize,
    waiting_approval: bool,
}

fn subagent_counts(s: &State, root_id: &str) -> SubagentCounts {
    let sessions = &s.sidebar.store.sessions;
    let mut queue: Vec<&str> = vec![root_id];
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    visited.insert(root_id);

    let mut total = 0usize;
    let mut running = 0usize;
    let mut waiting_approval = false;

    let mut head = 0usize;
    while head < queue.len() {
        let parent_id = queue[head];
        head += 1;
        for cand in sessions {
            if cand.archived || cand.kind == SessionKind::Advisor {
                continue;
            }
            if cand.parent.as_deref() != Some(parent_id) {
                continue;
            }
            if !visited.insert(cand.id.as_str()) {
                continue;
            }
            total += 1;
            let obs_state = cand.observed.as_ref().map(|o| o.state);
            let is_wait = obs_state == Some(ObservedState::RequiresAction)
                || s.sidebar
                    .store
                    .pending
                    .get(&cand.id)
                    .is_some_and(|p| p.approvals + p.asks > 0);
            let is_run = is_wait
                || obs_state == Some(ObservedState::Running)
                || is_session_running(cand, &s.sidebar.store.activities, &s.sidebar.store.pending);
            if is_run {
                running += 1;
            }
            if is_wait {
                waiting_approval = true;
            }
            queue.push(cand.id.as_str());
        }
    }

    SubagentCounts {
        total,
        running,
        waiting_approval,
    }
}

/// Effective live activity for a row (`turnActivity` in `SessionItem.tsx`).
fn effective_activity(s: &State, sess: &SessionSummary) -> LiveActivity {
    let act = s
        .sidebar
        .store
        .activities
        .get(&sess.id)
        .copied()
        .unwrap_or(LiveActivity::Idle);
    if act == LiveActivity::Idle && sess.running {
        LiveActivity::Thinking
    } else {
        act
    }
}

/// Render the leading activity glyph (`SessionActivity` in `SessionItem.tsx`), if non-idle.
fn activity_glyph(activity: LiveActivity, t: Tok) -> Option<El> {
    let (glyph, label) = match activity {
        LiveActivity::Idle => return None,
        LiveActivity::Harvesting => (harvest_indicator(14.0, t.status_info_fg), "Harvesting"),
        LiveActivity::Thinking => (thinking_indicator(14.0, t.status_info_fg), "Thinking"),
        LiveActivity::Reasoning => (
            crate::sidebar::indicators::animate_pulse(icons::brain(14.0, t.status_success_fg)),
            "Reasoning",
        ),
        LiveActivity::Streaming => (
            crate::sidebar::indicators::animate_pulse(icons::pencil_line(14.0, t.status_success_fg)),
            "Replying",
        ),
        LiveActivity::Tool => (
            crate::sidebar::indicators::animate_pulse(icons::wrench(14.0, t.status_success_fg)),
            "Running a tool",
        ),
        LiveActivity::Waiting => (
            el().size(14.0, 14.0)
                .center()
                .child(pulse_dot(6.0, t.status_warning_fg)),
            "Waiting for input",
        ),
    };
    Some(
        el().size(14.0, 14.0)
            .center()
            .help(label)
            .child(glyph),
    )
}

/// Compact `12px` indicator + optional count badge for `SessionPending`.
fn pending_badge(icon: El, count: usize, color: Color, tip: String) -> El {
    let mut b = row().items_center().gap(2.0).help(tip).child(icon);
    if count > 1 {
        b = b.child(
            text(count.to_string())
                .font(text_px(10.0, 14.0, weight::MEDIUM).features("'tnum' 1"))
                .color(color),
        );
    }
    b
}

/// Render pending-work indicators (`SessionPending` in `SessionItem.tsx`: approvals/asks, jobs,
/// live PTYs, pending reminders).
fn pending_indicators(pending: &PendingCounts, t: Tok) -> Option<El> {
    let attention = pending.approvals + pending.asks;
    if attention == 0 && pending.jobs == 0 && pending.ptys == 0 && pending.reminders == 0 {
        return None;
    }

    let mut strip = row().items_center().gap(4.0);

    if attention > 0 {
        let tip = if attention == 1 {
            "1 pending approval or question".to_owned()
        } else {
            format!("{attention} pending approvals or questions")
        };
        strip = strip.child(pending_badge(
            icons::circle_alert(12.0, t.status_warning_fg),
            attention,
            t.status_warning_fg,
            tip,
        ));
    }

    if pending.jobs > 0 {
        let tip = if pending.jobs == 1 {
            "1 background job".to_owned()
        } else {
            format!("{} background jobs", pending.jobs)
        };
        strip = strip.child(pending_badge(
            icons::cog(12.0, t.status_success_fg).looping(rune::LoopSpec::rotation(3.0)),
            pending.jobs,
            t.status_success_fg,
            tip,
        ));
    }

    if pending.ptys > 0 {
        let tip = if pending.ptys == 1 {
            "Terminal running".to_owned()
        } else {
            format!("{} terminals running", pending.ptys)
        };
        strip = strip.child(pending_badge(
            pty_icon(true, 12.0, t.status_success_fg),
            pending.ptys,
            t.status_success_fg,
            tip,
        ));
    }

    if pending.reminders > 0 {
        let tip = if pending.reminders == 1 {
            "1 reminder pending".to_owned()
        } else {
            format!("{} reminders pending", pending.reminders)
        };
        strip = strip.child(pending_badge(
            icons::timer(12.0, t.project_plum),
            pending.reminders,
            t.project_plum,
            tip,
        ));
    }

    Some(strip)
}

/// Clickable subagent count pill (`SessionSubagents` in `SessionItem.tsx` + `agent_tree::toggle_tree`).
fn subagents_pill(
    s: &State,
    t: Tok,
    session_id: &str,
    row_key: &str,
    counts: &SubagentCounts,
) -> El {
    let expanded = s.sidebar.tree.expanded_roots.contains(session_id);
    let icon_color = if counts.waiting_approval {
        t.status_warning_fg
    } else if counts.running > 0 {
        t.status_success_fg
    } else {
        t.fg_tertiary
    };
    let tip = if counts.running > 0 {
        format!(
            "{} of {} subagent{} running",
            counts.running,
            counts.total,
            if counts.total == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "{} subagent{}",
            counts.total,
            if counts.total == 1 { "" } else { "s" }
        )
    };

    let root_id = session_id.to_owned();
    el().key(format!("sidebar/subagents/{row_key}"))
        .role("button")
        .label(tip.clone())
        .help(tip)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .size(18.0, 18.0)
        .center()
        .radius(4.0)
        .fill(if expanded {
            t.sidebar_accent
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.sidebar_accent)
        .press_fill(t.sidebar_accent)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            toggle_tree(s, &root_id);
        })
        .child(if counts.running > 0 && !counts.waiting_approval {
            crate::sidebar::indicators::animate_pulse(icons::network(14.0, icon_color))
        } else {
            icons::network(14.0, icon_color)
        })
}

/// Compact muted machine badge for remote/mesh sessions (`MachineChip` in `SessionItem.tsx`).
fn machine_chip(name: &str, epoch: u32, t: Tok) -> El {
    row()
        .h(16.0)
        .shrink_by(6.0)
        .min_w(0.0)
        .max_w(84.0)
        .px(4.0)
        .items_center()
        .radius(4.0)
        .fill(t.sidebar_accent)
        .help(format!("runs on {name} · epoch {epoch}"))
        .child(
            text(name)
                .font(text_px(10.0, 16.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .min_w(0.0)
                .shrink()
                .truncate(),
        )
}

/// Multi-select checkbox rendered at the left of a row while `selecting` is active.
fn select_checkbox(selected: bool, t: Tok) -> El {
    let mut box_el = el()
        .size(16.0, 16.0)
        .center()
        .radius(4.0)
        .a11y_hidden();
    if selected {
        box_el = box_el
            .fill(t.foreground)
            .border(1.0, t.foreground)
            .child(icons::check(12.0, t.background));
    } else {
        box_el = box_el
            .fill(Color::TRANSPARENT)
            .border(1.0, t.fg_tertiary);
    }
    box_el
}

/// Inline rename input (`SessionEdit` in `SessionItem.tsx`).
pub fn session_edit(s: &State, t: Tok, dark: bool, session_id: &str) -> El {
    let bg = if dark {
        t.input.alpha(0.3)
    } else {
        Color::TRANSPARENT
    };
    let ring = control_ring_color(&t, dark, false);

    text_input(&s.sidebar.item.edit_title, text_sm(weight::NORMAL))
        .key(rename_input_key(session_id))
        .label("Rename chat")
        .single_line()
        .align_y(Align::Center)
        .autofocus()
        .h(36.0)
        .w_full()
        .min_w(0.0)
        .shrink()
        .px(10.0)
        .py(4.0)
        .radius(10.0)
        .fill(bg)
        .border(1.0, t.input)
        .box_shadow(shadow_xs())
        .color(t.foreground)
        .caret(t.foreground, t.primary.alpha(0.25))
        .focus_border(t.ring)
        .focus_ring(3.0, 0.0, ring)
        .focus_ring_always()
        .on_edit(|s: &mut State| &mut s.sidebar.item.edit_title)
        .on_submit(|s: &mut State, tx: &mut Tx| commit_rename(s, tx))
        .on_input_key(|s: &mut State, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key == Key::Escape {
                cancel_rename(s);
                true
            } else {
                false
            }
        })
        .on_focus_change(|s: &mut State, focused: bool, tx: &mut Tx| {
            if !focused && s.sidebar.item.editing_id.is_some() {
                commit_rename(s, tx);
            }
        })
}

/// Render one session row inside `El::virtual_rows` (receives `Tok` + `dark`, no `Cx`).
pub fn session_item_row(
    s: &State,
    t: Tok,
    dark: bool,
    session_id: &str,
    in_active: bool,
    lingering: bool,
) -> El {
    let row_key = row_key_for(session_id, in_active);

    let Some(sess) = s.sidebar.store.sessions.iter().find(|x| x.id == session_id) else {
        return el().key(format!("sidebar/row/{row_key}")).w_full().h(0.0);
    };

    // Inline rename mode replaces the row with a compact single-line text input.
    if s.sidebar.item.editing_id.as_deref() == Some(session_id) {
        return el()
            .key(format!("sidebar/row/{row_key}"))
            .w_full()
            .min_w(0.0)
            .child(session_edit(s, t, dark, session_id));
    }

    let now = if s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        crate::composer_meta::money::now_ms()
    };
    let shown = display_title(sess, now);
    let tip = if sess.tags.is_empty() {
        shown.clone()
    } else {
        format!("{shown} · {}", sess.tags.join(", "))
    };

    let is_open = matches!(&s.route, Route::Session(open_id) if open_id == session_id);
    let is_running = is_session_running(sess, &s.sidebar.store.activities, &s.sidebar.store.pending);
    let is_selected = s.sidebar.list.selected_ids.contains(session_id);
    let selecting = !s.sidebar.list.selected_ids.is_empty();
    let is_unread = !is_open && s.sidebar.store.unread.contains(session_id);
    let activity = effective_activity(s, sess);
    let two_row = in_active || sess.pinned || is_open || is_running;
    let hide_project = !in_active && !sess.pinned && !sess.archived && sess.project.is_some();
    let can_popout = s.new_chat.can_popout;

    let anchor_key = format!("sidebar/menu-btn/{row_key}");
    let is_menu_open = s
        .sidebar
        .menu
        .open_target
        .as_ref()
        .is_some_and(|m| m.anchor_key == anchor_key);

    // Build line-1 content (leading glyphs -> truncated title -> inline markers -> trailing chips).
    // Matches React `SessionItem.tsx`: title takes the free width (`grow(1.0).shrink_by(1.0)`) and
    // trailing chips yield first; hover actions float on hover instead of stealing permanent width.
    let mut line1 = row().w_full().min_w(0.0).items_center().gap(6.0);

    if selecting {
        line1 = line1.child(select_checkbox(is_selected, t));
    }

    if is_unread {
        line1 = line1.child(pulse_dot(6.0, t.fg_accent));
    }

    // Leading glyph (`14px`): live activity takes precedence; otherwise pin (when pinned) and/or external harness.
    if let Some(act_el) = activity_glyph(activity, t) {
        line1 = line1.child(act_el);
    } else if sess.pinned {
        line1 = line1.child(
            el().size(14.0, 14.0)
                .center()
                .help("Pinned")
                .child(icons::pin(14.0, t.fg_tertiary.alpha(0.70))),
        );
    }

    if is_harness_session(sess.agent.as_deref()) {
        let agent_name = sess.agent.as_deref().unwrap_or_default();
        line1 = line1.child(
            el().size(14.0, 14.0)
                .center()
                .help(agent_name)
                .child(harness_glyph(sess.agent.as_deref(), 14.0, t.fg_tertiary)),
        );
    }

    // Compact pending-work glyphs & running subagent icon (matching React `SessionPending` & `SessionSubagents`).
    if let Some(pending) = s.sidebar.store.pending.get(session_id)
        && let Some(pending_el) = pending_indicators(pending, t)
    {
        line1 = line1.child(pending_el);
    }

    let sub_counts = subagent_counts(s, session_id);
    let sub_expanded = s.sidebar.tree.expanded_roots.contains(session_id);
    if sub_counts.running > 0 || (sub_counts.total > 0 && sub_expanded) {
        line1 = line1.child(subagents_pill(s, t, session_id, &row_key, &sub_counts));
    }

    let title_weight = if is_open || is_unread {
        weight::MEDIUM
    } else {
        weight::NORMAL
    };
    let title_color = if is_open {
        t.sidebar_accent_foreground
    } else if sess.archived {
        t.fg_tertiary
    } else {
        t.sidebar_foreground
    };

    line1 = line1.child(
        text(shown)
            .font(text_sm(title_weight))
            .color(title_color)
            .min_w(64.0)
            .grow(1.0)
            .shrink_by(1.0)
            .truncate(),
    );

    // Inline context markers shown on 1-row items only (2-row items display the context chip).
    if !two_row {
        match sess.memory {
            MemoryMode::Endless => {
                line1 = line1.child(
                    text("∞")
                        .font(text_px(14.0, 16.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .help("Fractal context"),
                );
            }
            MemoryMode::Log => {
                line1 = line1.child(
                    text("log")
                        .font(text_px(10.0, 16.0, weight::NORMAL).family(font::MONO))
                        .color(t.fg_tertiary)
                        .help("Log context"),
                );
            }
            MemoryMode::Epochs => {}
        }
    }

    if let Some(machine_name) = row_machine_name(sess, s.pickers.mesh.as_ref()) {
        line1 = line1.child(machine_chip(&machine_name, sess.epoch, t));
    }

    // Assemble the clickable row surface (1-row vs 2-row geometry).
    // No permanent unhovered right padding is wasted on invisible hover actions; the hover cluster
    // floats over the right edge on hover with an opaque `sidebar_accent` pill backdrop.
    let mut item_btn = if two_row {
        let mut body = col()
            .w_full()
            .min_w(0.0)
            .min_h(54.0)
            .px(10.0)
            .py(6.0)
            .gap(4.0)
            .radius(10.0)
            .child(line1);
        if let Some(chips) = session_meta_chips(s, t, sess, hide_project) {
            body = body.child(chips);
        }
        body
    } else {
        line1
            .h(36.0)
            .px(10.0)
            .radius(10.0)
    };

    // Row background, hover, selection ring, and opacity states.
    if is_open {
        item_btn = item_btn
            .fill(t.sidebar_accent)
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent);
    } else if is_selected {
        item_btn = item_btn
            .fill(t.sidebar_accent.alpha(0.75))
            .border(1.0, t.sidebar_ring.alpha(0.35))
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent);
    } else {
        item_btn = item_btn
            .fill(Color::TRANSPARENT)
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent);
    }

    if lingering {
        item_btn = item_btn.opacity(0.70);
    } else if sess.archived && !is_open {
        item_btn = item_btn.opacity(0.78);
    }

    // Primary click, modifier clicks (Shift / Cmd-Ctrl / Shift+Cmd-Ctrl), and right-click menu.
    let sid_press = session_id.to_owned();
    let sid_shift = session_id.to_owned();
    let sid_cmd = session_id.to_owned();
    let sid_shift_cmd = session_id.to_owned();
    let sid_ctx = session_id.to_owned();
    let anchor_ctx = anchor_key.clone();

    item_btn = item_btn
        .key(format!("sidebar/item/{row_key}"))
        .role("button")
        .label(tip.clone())
        .help(tip)
        .a11y_selected(is_selected || is_open)
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if !s.sidebar.list.selected_ids.is_empty() {
                apply_selection(s, &sid_press, false, true);
            } else {
                let target = open_target(&sid_press, &s.sidebar.store.sessions).to_owned();
                navigate(s, Route::Session(target), tx);
            }
        })
        .on_press_with(Mods::SHIFT, move |s: &mut State, _tx: &mut Tx| {
            apply_selection(s, &sid_shift, true, false);
        })
        .on_press_with(Mods::CMD, move |s: &mut State, _tx: &mut Tx| {
            apply_selection(s, &sid_cmd, false, true);
        })
        .on_press_with(
            Mods::SHIFT.union(Mods::CMD),
            move |s: &mut State, _tx: &mut Tx| {
                apply_selection(s, &sid_shift_cmd, true, true);
            },
        )
        .on_secondary_press(move |s: &mut State, p: PointerPress, _tx: &mut Tx| {
            open_session_menu(
                s,
                SessionMenuTarget {
                    session_id: sid_ctx.clone(),
                    anchor_key: anchor_ctx.clone(),
                    pointer_rect: Some([p.x, p.y, 1.0, 1.0]),
                },
            );
        });

    // Hover-revealed action cluster pinned top-right (`SidebarPopoutButton` + `⋯` menu trigger)
    // with a matching `sidebar_accent` pill backing so hovered buttons stay crisp over full-width titles.
    let sid_menu = session_id.to_owned();
    let anchor_menu = anchor_key.clone();
    let menu_btn = el()
        .key(anchor_key)
        .role("button")
        .label("Chat options")
        .help("Chat options")
        .focusable(true)
        .focus_on_press()
        .press_on_return()
        .hover_group()
        .cursor(Cursor::Pointer)
        .size(24.0, 24.0)
        .center()
        .radius(6.0)
        .fill(if is_menu_open {
            t.accent.alpha(0.5)
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(t.accent.alpha(0.5))
        .press_fill(t.accent)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            let same_open = s
                .sidebar
                .menu
                .open_target
                .as_ref()
                .is_some_and(|m| m.anchor_key == anchor_menu);
            if same_open {
                close_session_menu(s);
            } else {
                open_session_menu(
                    s,
                    SessionMenuTarget {
                        session_id: sid_menu.clone(),
                        anchor_key: anchor_menu.clone(),
                        pointer_rect: None,
                    },
                );
            }
        })
        .child(
            icons::more_horizontal(
                14.0,
                if is_menu_open {
                    t.foreground
                } else {
                    t.fg_tertiary
                },
            )
            .group_color(t.foreground),
        );

    let mut actions = row()
        .key(format!("sidebar/actions/{row_key}"))
        .pin(None, Some(5.0), Some(6.0), None)
        .items_center()
        .gap(2.0)
        .px(2.0)
        .py(1.0)
        .radius(6.0)
        .fill(t.sidebar_accent);
    actions = if is_menu_open {
        actions.opacity(1.0)
    } else {
        actions.group_opacity(0.0, 1.0)
    };
    if can_popout {
        actions = actions.child(sidebar_popout_button(
            t,
            &format!("sidebar/popout/{row_key}"),
            session_id.to_owned(),
        ));
    }
    actions = actions.child(menu_btn);

    el().key(format!("sidebar/row/{row_key}"))
        .w_full()
        .min_w(0.0)
        .clip_x()
        .hover_group()
        .child(item_btn)
        .child(actions)
}
