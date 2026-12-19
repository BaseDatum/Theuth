//! Collapsed 56 pt icon rail section icons (`RailSections`, `RailDesks`) and hover-dwell state.
//!
//! Ports `components/sidebar/Rail.tsx` (rail icon column + hover-dwell/close-delay state machine).
//! Owned by the `sidebar-rail` lane.

use std::collections::BTreeSet;
use std::time::Duration;

use rune::{Color, Cursor, Cx, El, HasPopup, Key, KeyEvent, Tx, col, el, text};

use crate::app::{Route, State};
use crate::composer_meta::money;
use crate::icons;
use crate::new_chat::pickers::defaults::{Lens, MAIN_ID};
use crate::new_chat::pickers::project_style::project_icon;
use crate::sidebar::indicators::{pulse_dot, thinking_indicator};
use crate::sidebar::rail_popover::rail_tip;
use crate::sidebar::session_tree::{self, Row};
use crate::sidebar::desks;
use crate::theme::{Tok, text_px, tok, weight};
use crate::wire::types::{AgentState, AgentStatus, AgentSummary};

/// Hover dwell before a rail section opens its popover (ms).
pub const HOVER_DWELL_MS: u64 = 120;
/// Grace period after the pointer leaves both trigger and popover before a hover-opened popover
/// closes, so the pointer can cross from the rail icon into the popover (`CLOSE_DELAY` in `Rail.tsx`).
pub const CLOSE_DELAY_MS: u64 = 150;
/// Chats listed inside a section popover before `"Show all N →"` (`POPOVER_CAP` in `Rail.tsx`).
pub const POPOVER_CAP: usize = 8;
/// Project icons shown in the rail before collapsing the remainder behind a `+N` overflow button.
pub const PROJECT_RAIL_CAP: usize = 8;

/// Identifies which section popover is open beside the collapsed 56 pt icon rail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailPopoverKind {
    Active,
    Pinned,
    /// `None` = Ungrouped bucket.
    Project(Option<String>),
    RunningElsewhere,
    /// Roster agent name for `PopDesk`.
    Desk(String),
}

/// State owned by the `sidebar-rail` lane (`State::sidebar.rail`).
#[derive(Default)]
pub struct RailState {
    pub open_popover: Option<RailPopoverKind>,
    pub hover_candidate: Option<RailPopoverKind>,
    pub hover_since_ms: u64,
    pub show_all_projects: bool,
    pub tip_text: Option<String>,
    /// True when the open popover was clicked/keyboard-opened or pinned by a nested menu/action.
    pub(crate) pinned_open: bool,
    /// True while the pointer hovers over the currently open popover's rail button.
    pub(crate) pointer_in_trigger: bool,
    /// True while the pointer hovers inside the `RailPopover` surface.
    pub(crate) pointer_in_popover: bool,
    /// Epoch ms when the pointer left both trigger and popover (drives `CLOSE_DELAY_MS`).
    pub(crate) close_since_ms: Option<u64>,
    /// Root session ids whose inline running-subagents drawer is expanded inside `PopChat`.
    pub(crate) expanded_subagents: BTreeSet<String>,
}

/// One chat item belonging to a rail section.
#[derive(Clone, Debug)]
pub(crate) struct RailSectionItem {
    pub session_id: String,
    pub lingering: bool,
}

/// One grouped rail section derived from `session_tree::build_rows`.
#[derive(Clone, Debug)]
pub(crate) struct RailSectionData {
    pub kind: RailPopoverKind,
    pub label: String,
    pub items: Vec<RailSectionItem>,
    pub running_count: usize,
}

/// One running subagent rendered under a `PopChat` row.
#[derive(Clone, Debug)]
pub(crate) struct RunningSubagent {
    pub id: String,
    pub name: String,
    pub state: AgentState,
}

/// Deterministic, unique element key for each rail trigger button (`PopoverAnchor::Key` target).
pub(crate) fn rail_button_key(kind: &RailPopoverKind) -> String {
    match kind {
        RailPopoverKind::Active => "sidebar/rail/sec/active".to_owned(),
        RailPopoverKind::Pinned => "sidebar/rail/sec/pinned".to_owned(),
        RailPopoverKind::Project(Some(name)) => format!("sidebar/rail/sec/proj/{name}"),
        RailPopoverKind::Project(None) => "sidebar/rail/sec/ungrouped".to_owned(),
        RailPopoverKind::RunningElsewhere => "sidebar/rail/sec/running-elsewhere".to_owned(),
        RailPopoverKind::Desk(name) => format!("sidebar/rail/desk/{name}"),
    }
}

/// Best available current epoch ms (prefers `store.now_ms` for deterministic headless scenes/tests).
pub(crate) fn current_now_ms(s: &State) -> u64 {
    if s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        money::now_ms()
    }
}

/// Wall-clock ms for interactive hover timers (live clock in interactive mode so idle periods never
/// produce stale timestamps; deterministic `store.now_ms` in headless scenes/tests).
fn hover_now_ms(s: &State) -> u64 {
    if rune::is_headless() && s.sidebar.store.now_ms > 0 {
        s.sidebar.store.now_ms
    } else {
        money::now_ms()
    }
}

/// True when `project` belongs to `lens` (`inLens` in `lib/lens.ts`).
pub(crate) fn in_lens(lens: &Lens, project: Option<&str>) -> bool {
    if lens.id == MAIN_ID {
        return true;
    }
    let Some(projects) = &lens.projects else {
        return true;
    };
    project.is_some_and(|p| projects.iter().any(|lp| lp == p))
}

/// Resolve the currently active root session id from `s.route`, walking parent/mirror links in O(1).
pub(crate) fn active_root_session_id(s: &State) -> Option<String> {
    let Route::Session(id) = &s.route else {
        return None;
    };
    Some(s.sidebar.store.index.root_of(id).to_owned())
}

/// True when an `AgentState` represents active/live work (`live` in `lib/session-tree.ts`).
pub(crate) fn is_agent_state_live(state: &AgentState) -> bool {
    matches!(
        state,
        AgentState::Running | AgentState::Awaiting { .. } | AgentState::Approval { .. }
    )
}

/// Collect running subagents for `root_id` from both `s.sidebar.tree.agents_by_root` and
/// `s.sidebar.store.index.subtree`, deduplicated by session id (`runningKey` in `Rail.tsx`).
pub(crate) fn running_subagents_for(s: &State, root_id: &str) -> Vec<RunningSubagent> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    if let Some(agents) = s.sidebar.tree.agents_by_root.get(root_id) {
        for a in agents {
            if is_agent_state_live(&a.state) && seen.insert(a.id.clone()) {
                out.push(RunningSubagent {
                    id: a.id.clone(),
                    name: if a.name.trim().is_empty() {
                        a.id.clone()
                    } else {
                        a.name.clone()
                    },
                    state: a.state.clone(),
                });
            }
        }
    }

    for sid in s.sidebar.store.index.subtree(root_id) {
        if seen.contains(sid.as_str()) {
            continue;
        }
        if let Some(sess) = s
            .sidebar
            .store
            .index
            .get(sid.as_str(), &s.sidebar.store.sessions)
            && session_tree::is_session_running(
                sess,
                &s.sidebar.store.activities,
                &s.sidebar.store.pending,
            )
        {
            seen.insert(sess.id.clone());
            let name = sess
                .name
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .or_else(|| {
                    let t = sess.title.trim();
                    (!t.is_empty()).then_some(t)
                })
                .unwrap_or("Subagent")
                .to_owned();
            out.push(RunningSubagent {
                id: sess.id.clone(),
                name,
                state: AgentState::Running,
            });
        }
    }

    out
}

/// Derive ordered rail sections (`Active`, `Pinned`, per-project buckets, `Ungrouped`) from the
/// cached uncollapsed `s.sidebar.store.rail_rows` snapshot (`railSections` in `Rail.tsx`), plus
/// the `running_elsewhere` count — zero `session_tree` tree walks inside `view`.
pub(crate) fn collect_rail_sections(s: &State) -> (Vec<RailSectionData>, usize) {
    let mut sections: Vec<RailSectionData> = Vec::new();
    for row in &s.sidebar.store.rail_rows {
        match row {
            Row::ArchivedToggle { .. } => break,
            Row::Header { key, label } => {
                let lower_key = key.to_ascii_lowercase();
                let lower_lbl = label.to_ascii_lowercase();
                if lower_lbl == "active" || lower_key.contains("active") {
                    sections.push(RailSectionData {
                        kind: RailPopoverKind::Active,
                        label: "Active".to_owned(),
                        items: Vec::new(),
                        running_count: 0,
                    });
                } else if lower_lbl == "pinned" || lower_key.contains("pinned") {
                    sections.push(RailSectionData {
                        kind: RailPopoverKind::Pinned,
                        label: "Pinned".to_owned(),
                        items: Vec::new(),
                        running_count: 0,
                    });
                } else {
                    // Day headers fold into the current project/ungrouped section; without projects
                    // the plain list becomes one `"Chats"` ungrouped section (`Rail.tsx:122`).
                    let needs_chats = match sections.last() {
                        None => true,
                        Some(cur) => {
                            matches!(cur.kind, RailPopoverKind::Active | RailPopoverKind::Pinned)
                        }
                    };
                    if needs_chats {
                        sections.push(RailSectionData {
                            kind: RailPopoverKind::Project(None),
                            label: "Chats".to_owned(),
                            items: Vec::new(),
                            running_count: 0,
                        });
                    }
                }
            }
            Row::Project { name, running, .. } => {
                let label = name.clone().unwrap_or_else(|| "Ungrouped".to_owned());
                sections.push(RailSectionData {
                    kind: RailPopoverKind::Project(name.clone()),
                    label,
                    items: Vec::new(),
                    running_count: *running,
                });
            }
            Row::Session { id, lingering, .. } => {
                if sections.is_empty() {
                    sections.push(RailSectionData {
                        kind: RailPopoverKind::Project(None),
                        label: "Chats".to_owned(),
                        items: Vec::new(),
                        running_count: 0,
                    });
                }
                if let Some(cur) = sections.last_mut() {
                    cur.items.push(RailSectionItem {
                        session_id: id.clone(),
                        lingering: *lingering,
                    });
                }
            }
            Row::AgentTree { .. } => {}
        }
    }

    // Active, Pinned, and Ungrouped only show when they have items; explicit project buckets keep
    // their entry even when empty if `build_rows` emitted them.
    sections.retain(|sec| match sec.kind {
        RailPopoverKind::Project(Some(_)) => true,
        _ => !sec.items.is_empty(),
    });

    let running_elsewhere = s
        .sidebar
        .store
        .rail_elsewhere
        .max(s.sidebar.store.running_elsewhere);
    (sections, running_elsewhere)
}

/// Active roster agents ordered with `theuth` first (`deskList` in `lib/desks.ts`).
pub(crate) fn active_desk_agents(agents: &[AgentSummary]) -> Vec<&AgentSummary> {
    let mut seen = BTreeSet::new();
    let mut out: Vec<&AgentSummary> = agents
        .iter()
        .filter(|a| {
            !matches!(a.status, AgentStatus::Proposed | AgentStatus::Invalid)
                && seen.insert(a.file.name.as_str())
        })
        .collect();
    out.sort_by_key(|a| if a.file.name == "theuth" { 0u8 } else { 1u8 });
    out
}

/// Shortest distinguishing prefix (1..=3 chars, Title-cased) per agent name (`deskLabels` in `Desks.tsx`).
pub(crate) fn desk_monograms(names: &[&str]) -> Vec<String> {
    let lower: Vec<Vec<char>> = names
        .iter()
        .map(|n| n.to_lowercase().chars().collect())
        .collect();
    names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut k = 1usize;
            while k < 3
                && lower.iter().enumerate().any(|(j, other)| {
                    j != i && other.len() >= k && lower[i].len() >= k && other[..k] == lower[i][..k]
                })
            {
                k += 1;
            }
            let prefix: String = name.chars().take(k).collect();
            let mut chars = prefix.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().to_string();
                    out.push_str(&chars.as_str().to_lowercase());
                    out
                }
                None => "?".to_owned(),
            }
        })
        .collect()
}

/// True when a roster agent's status is `Working` or its desk session has a live turn in flight.
pub(crate) fn is_desk_working(s: &State, agent: &AgentSummary) -> bool {
    if agent.status == AgentStatus::Working {
        return true;
    }
    let Some(desk_id) = agent.desk.as_deref() else {
        return false;
    };
    s.sidebar
        .store
        .index
        .get(desk_id, &s.sidebar.store.sessions)
        .is_some_and(|sess| {
            session_tree::is_session_running(
                sess,
                &s.sidebar.store.activities,
                &s.sidebar.store.pending,
            )
        })
}

/// True when the active route is this agent's desk session or one of its streams/subagents.
pub(crate) fn is_desk_active(s: &State, agent: &AgentSummary) -> bool {
    if s.sidebar.desks.active_desk_agent.as_deref() == Some(agent.file.name.as_str()) {
        return true;
    }
    let Route::Session(route_id) = &s.route else {
        return false;
    };
    let Some(desk_id) = agent.desk.as_deref() else {
        return false;
    };
    if route_id == desk_id {
        return true;
    }
    s.sidebar.store.index.root_of(route_id) == desk_id
}

/// Human-readable status word for a roster agent desk (`PopDesk` / tooltip).
pub(crate) fn desk_status_label(s: &State, agent: &AgentSummary) -> &'static str {
    if s.sidebar.desks.opening_agent.as_deref() == Some(agent.file.name.as_str()) {
        return "opening";
    }
    if is_desk_working(s, agent) {
        return "working";
    }
    match agent.status {
        AgentStatus::Blocked => "blocked",
        AgentStatus::Paused => "paused",
        AgentStatus::Unreachable => "unreachable",
        AgentStatus::Working => "working",
        AgentStatus::Idle | AgentStatus::Proposed | AgentStatus::Invalid => "idle",
    }
}

/// Status dot colour for a roster agent desk (`CONTRACT.md` + `Desks.tsx`).
pub(crate) fn desk_status_color(t: &Tok, s: &State, agent: &AgentSummary) -> Color {
    if is_desk_working(s, agent) {
        t.status_success_fg
    } else {
        match agent.status {
            AgentStatus::Blocked | AgentStatus::Paused => t.status_warning_fg,
            AgentStatus::Unreachable => t.status_danger_fg,
            AgentStatus::Working => t.status_success_fg,
            AgentStatus::Idle | AgentStatus::Proposed | AgentStatus::Invalid => {
                t.fg_tertiary.alpha(0.55)
            }
        }
    }
}

/// Pin the currently open popover (e.g. when a nested menu, project options, or subagent toggle opens).
pub(crate) fn pin_open_popover(s: &mut State) {
    if s.sidebar.rail.open_popover.is_some() {
        s.sidebar.rail.pinned_open = true;
        s.sidebar.rail.close_since_ms = None;
    }
}

/// Hover handler called from the `RailPopover` surface so crossing from a rail icon into its
/// popover keeps it open and leaving starts the `CLOSE_DELAY_MS` timer.
///
/// Always calls `tx.live_only()` because it never mutates `open_popover` directly.
pub(crate) fn on_popover_hover_change(s: &mut State, inside: bool, tx: &mut Tx) {
    s.sidebar.rail.pointer_in_popover = inside;
    if inside {
        s.sidebar.rail.close_since_ms = None;
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
    } else if s.sidebar.rail.open_popover.is_some()
        && !s.sidebar.rail.pinned_open
        && !s.sidebar.rail.pointer_in_trigger
    {
        s.sidebar.rail.close_since_ms = Some(hover_now_ms(s));
        tx.wake_after_key(
            crate::bg::wake_keys::SIDEBAR_RAIL_HOVER,
            Duration::from_millis(CLOSE_DELAY_MS),
        );
    }
    tx.live_only();
}

/// Delayed hover handler for collapsed rail triggers (`.hover_delays(HOVER_DWELL_MS, CLOSE_DELAY_MS)`):
/// - `inside == true` arrives after the pointer has already dwelled `HOVER_DWELL_MS` (120 ms), so
///   the popover opens directly (or calls `tx.live_only()` if already open on the same section).
/// - `inside == false` arrives after the pointer has already stayed out `CLOSE_DELAY_MS` (150 ms),
///   closing only when `!pointer_in_popover && !pinned_open && !nested_open`, and calling
///   `tx.live_only()` whenever `open_popover` did not change.
fn on_trigger_hover_change(s: &mut State, kind: &RailPopoverKind, inside: bool, tx: &mut Tx) {
    if s.sidebar.shell.open {
        tx.live_only();
        return;
    }

    if inside {
        let prev_open = s.sidebar.rail.open_popover.clone();
        let lib_was_open = s.sidebar.library.open;

        s.sidebar.rail.pointer_in_trigger = true;
        s.sidebar.rail.hover_candidate = None;
        s.sidebar.rail.close_since_ms = None;
        tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);

        if s.sidebar.rail.open_popover.as_ref() != Some(kind) {
            s.sidebar.rail.pinned_open = false;
            s.sidebar.rail.pointer_in_popover = false;
            crate::sidebar::library_popover::close_if_rail_hover(s);
            s.sidebar.rail.open_popover = Some(kind.clone());
            s.sidebar.rail.expanded_subagents.clear();
        }

        let lib_changed = s.sidebar.library.open != lib_was_open;
        if lib_changed {
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_LIBRARY_HOVER);
        }
        if s.sidebar.rail.open_popover == prev_open && !lib_changed {
            tx.live_only();
        }
    } else {
        if s.sidebar.rail.hover_candidate.as_ref() == Some(kind) {
            s.sidebar.rail.hover_candidate = None;
        }
        if s.sidebar.rail.open_popover.as_ref() != Some(kind) {
            tx.live_only();
            return;
        }

        s.sidebar.rail.pointer_in_trigger = false;
        let nested_open = s.sidebar.menu.open_target.is_some()
            || s.sidebar.menu.delete_confirm_id.is_some()
            || s.sidebar.list.project_menu_target.is_some()
            || s.sidebar.item.editing_id.is_some();

        if nested_open {
            s.sidebar.rail.pinned_open = true;
            s.sidebar.rail.close_since_ms = None;
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            tx.live_only();
        } else if !s.sidebar.rail.pointer_in_popover && !s.sidebar.rail.pinned_open {
            s.sidebar.rail.close_since_ms = None;
            tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
            if s.sidebar.rail.open_popover.take().is_some() {
                s.sidebar.rail.expanded_subagents.clear();
            } else {
                tx.live_only();
            }
        } else {
            tx.live_only();
        }
    }
}

fn on_section_click(s: &mut State, kind: RailPopoverKind, tx: &mut Tx) {
    s.sidebar.rail.hover_candidate = None;
    s.sidebar.rail.close_since_ms = None;
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
    if s.sidebar.rail.open_popover.as_ref() == Some(&kind) {
        if s.sidebar.rail.pinned_open {
            close_popover(s);
        } else {
            // Clicking a hover-opened popover pins it open (`Rail.tsx:245`).
            s.sidebar.rail.pinned_open = true;
            tx.live_only();
        }
    } else {
        s.sidebar.rail.open_popover = Some(kind);
        s.sidebar.rail.pinned_open = true;
        s.sidebar.rail.expanded_subagents.clear();
    }
}

fn on_trigger_arrow_right(
    s: &mut State,
    kind: &RailPopoverKind,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if ev.key != Key::Right || ev.mods.cmd || ev.mods.ctrl || ev.mods.alt {
        return false;
    }
    s.sidebar.rail.hover_candidate = None;
    s.sidebar.rail.close_since_ms = None;
    tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
    s.sidebar.rail.open_popover = Some(kind.clone());
    s.sidebar.rail.pinned_open = true;
    s.sidebar.rail.expanded_subagents.clear();
    true
}

/// Build one 36×36 (`rounded-[10px]`) collapsed rail section button (`RAIL_ITEM` in `Rail.tsx`).
fn rail_icon_button(
    t: &Tok,
    kind: RailPopoverKind,
    aria_label: String,
    tip_label: String,
    is_active: bool,
    is_open: bool,
    any_popover_open: bool,
    content: El,
    badge: Option<El>,
    on_click: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    let key = rail_button_key(&kind);
    let bg = if is_active || is_open {
        t.sidebar_accent
    } else {
        Color::TRANSPARENT
    };

    let hover_kind = kind.clone();
    let key_kind = kind;

    let mut btn = el()
        .key(key)
        .role("button")
        .label(aria_label)
        .focusable(true)
        .press_on_return()
        .has_popup(HasPopup::Dialog)
        .expanded(is_open)
        .controls("sidebar/rail/popover/content")
        .size(36.0, 36.0)
        .center()
        .radius(10.0)
        .fill(bg)
        .hover_fill(t.sidebar_accent)
        .press_fill(t.sidebar_accent.alpha(0.85))
        .cursor(Cursor::Pointer)
        .hover_delays(
            Duration::from_millis(HOVER_DWELL_MS),
            Duration::from_millis(CLOSE_DELAY_MS),
        )
        .on_hover_change(move |s: &mut State, inside: bool, tx: &mut Tx| {
            on_trigger_hover_change(s, &hover_kind, inside, tx);
        })
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            on_trigger_arrow_right(s, &key_kind, ev, tx)
        })
        .on_press(on_click)
        .child(content);

    if let Some(b) = badge {
        btn = btn.child(b);
    }

    rail_tip(btn, tip_label, any_popover_open)
}

/// 6 px running indicator dot framed by a 2 px sidebar-coloured ring cutout (`ICON_MARK` / bottom-right dot).
fn running_corner_dot(t: &Tok, bottom_right: bool) -> El {
    let mut ring = el()
        .size(10.0, 10.0)
        .radius(9999.0)
        .fill(t.sidebar)
        .center()
        .a11y_hidden()
        .child(pulse_dot(6.0, t.status_success_fg));
    ring = if bottom_right {
        ring.pin(None, None, Some(3.0), Some(3.0))
    } else {
        ring.pin(None, Some(3.0), Some(3.0), None)
    };
    ring
}

/// Compact count pill pinned to the top-right corner of the Active rail button (`ICON_COUNT`).
fn active_count_badge(t: &Tok, count: usize, live: bool) -> El {
    let label = if count > 99 {
        "99+".to_owned()
    } else {
        count.to_string()
    };
    let fill = if live {
        t.status_success_fg
    } else {
        t.fg_tertiary
    };
    el()
        .h(14.0)
        .min_w(14.0)
        .px(3.0)
        .center()
        .radius(9999.0)
        .fill(fill)
        .border(1.5, t.sidebar)
        .pin(None, Some(2.0), Some(2.0), None)
        .a11y_hidden()
        .child(
            text(label)
                .font(text_px(9.0, 10.0, weight::SEMIBOLD))
                .color(t.primary_foreground),
        )
}

fn section_has_running(s: &State, sec: &RailSectionData) -> bool {
    if sec.running_count > 0 {
        return true;
    }
    let active_set = &s.sidebar.store.active_roots;
    if active_set.is_empty() && s.sidebar.tree.agents_by_root.is_empty() {
        return false;
    }
    sec.items.iter().any(|item| {
        (!item.lingering && active_set.contains(&item.session_id))
            || s.sidebar
                .tree
                .agents_by_root
                .get(&item.session_id)
                .is_some_and(|agents| agents.iter().any(|a| is_agent_state_live(&a.state)))
    })
}

/// Render the rail's Active, Pinned, per-project, Ungrouped, and RunningElsewhere section icons.
pub fn rail_sections(s: &State, cx: &mut Cx<State>) -> El {
    let t = *tok(cx);
    let (sections, running_elsewhere) = collect_rail_sections(s);
    let here_root = active_root_session_id(s);
    let any_open = s.sidebar.rail.open_popover.is_some();

    let mut active_sec: Option<&RailSectionData> = None;
    let mut pinned_sec: Option<&RailSectionData> = None;
    let mut project_secs: Vec<&RailSectionData> = Vec::new();
    let mut ungrouped_sec: Option<&RailSectionData> = None;

    for sec in &sections {
        match &sec.kind {
            RailPopoverKind::Active => active_sec = Some(sec),
            RailPopoverKind::Pinned => pinned_sec = Some(sec),
            RailPopoverKind::Project(Some(_)) => project_secs.push(sec),
            RailPopoverKind::Project(None) => ungrouped_sec = Some(sec),
            RailPopoverKind::RunningElsewhere | RailPopoverKind::Desk(_) => {}
        }
    }

    let mut column = col()
        .key("sidebar/rail/sections")
        .w_full()
        .items_center()
        .gap(4.0);

    // 1. Active section (shown only when active/lingering roots > 0).
    if let Some(sec) = active_sec {
        let is_open = s.sidebar.rail.open_popover.as_ref() == Some(&RailPopoverKind::Active);
        let is_active = here_root
            .as_deref()
            .is_some_and(|h| sec.items.iter().any(|i| i.session_id == h));
        let has_live = sec.items.iter().any(|i| !i.lingering);
        let icon_color = if is_active || is_open {
            t.sidebar_accent_foreground
        } else if has_live {
            t.status_info_fg
        } else {
            t.fg_secondary
        };
        let glyph = if has_live {
            thinking_indicator(18.0, icon_color)
        } else {
            icons::activity(18.0, icon_color)
        };
        let count = sec.items.len();
        let label = format!("Active, {count} chat{}", if count == 1 { "" } else { "s" });
        let badge = Some(active_count_badge(&t, count, has_live));

        column = column.child(rail_icon_button(
            &t,
            RailPopoverKind::Active,
            label.clone(),
            label,
            is_active,
            is_open,
            any_open,
            glyph,
            badge,
            |s: &mut State, tx: &mut Tx| on_section_click(s, RailPopoverKind::Active, tx),
        ));
    }

    // 2. Pinned section (shown only when pinned roots > 0).
    if let Some(sec) = pinned_sec {
        let is_open = s.sidebar.rail.open_popover.as_ref() == Some(&RailPopoverKind::Pinned);
        let is_active = here_root
            .as_deref()
            .is_some_and(|h| sec.items.iter().any(|i| i.session_id == h));
        let icon_color = if is_active || is_open {
            t.sidebar_accent_foreground
        } else {
            t.fg_secondary
        };
        let running = section_has_running(s, sec);
        let count = sec.items.len();
        let label = format!("Pinned, {count} chat{}", if count == 1 { "" } else { "s" });
        let badge = running.then(|| running_corner_dot(&t, true));

        column = column.child(rail_icon_button(
            &t,
            RailPopoverKind::Pinned,
            label.clone(),
            label,
            is_active,
            is_open,
            any_open,
            icons::pin(18.0, icon_color),
            badge,
            |s: &mut State, tx: &mut Tx| on_section_click(s, RailPopoverKind::Pinned, tx),
        ));
    }

    // 3. Per-project icon buttons in active space (respecting `show_all_projects` cap).
    let total_projects = project_secs.len();
    let capped = !s.sidebar.rail.show_all_projects && total_projects > PROJECT_RAIL_CAP;
    let visible_projects = if capped {
        &project_secs[..PROJECT_RAIL_CAP]
    } else {
        &project_secs[..]
    };

    for sec in visible_projects {
        let RailPopoverKind::Project(Some(proj_name)) = &sec.kind else {
            continue;
        };
        let is_open = s.sidebar.rail.open_popover.as_ref() == Some(&sec.kind);
        let is_active = here_root
            .as_deref()
            .is_some_and(|h| sec.items.iter().any(|i| i.session_id == h));
        let running = section_has_running(s, sec);
        let count = sec.items.len();
        let label = format!(
            "{proj_name}, {count} chat{}",
            if count == 1 { "" } else { "s" }
        );
        let glyph = project_icon(s, cx, Some(proj_name.as_str()), 18.0);
        let badge = running.then(|| running_corner_dot(&t, true));
        let click_kind = sec.kind.clone();

        column = column.child(rail_icon_button(
            &t,
            sec.kind.clone(),
            label.clone(),
            label,
            is_active,
            is_open,
            any_open,
            glyph,
            badge,
            move |s: &mut State, tx: &mut Tx| on_section_click(s, click_kind.clone(), tx),
        ));
    }

    if capped {
        let remaining = total_projects - PROJECT_RAIL_CAP;
        let overflow_label = format!(
            "Show {remaining} more project{}",
            if remaining == 1 { "" } else { "s" }
        );
        let btn = el()
            .key("sidebar/rail/sec/proj-more")
            .role("button")
            .label(overflow_label.clone())
            .focusable(true)
            .press_on_return()
            .size(36.0, 36.0)
            .center()
            .radius(10.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent.alpha(0.85))
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.rail.show_all_projects = true;
            })
            .child(
                text(format!("+{remaining}"))
                    .font(text_px(11.0, 14.0, weight::SEMIBOLD))
                    .color(t.fg_secondary),
            );
        column = column.child(rail_tip(btn, overflow_label, any_open));
    } else if s.sidebar.rail.show_all_projects && total_projects > PROJECT_RAIL_CAP {
        let collapse_label = "Show fewer projects".to_owned();
        let btn = el()
            .key("sidebar/rail/sec/proj-less")
            .role("button")
            .label(collapse_label.clone())
            .focusable(true)
            .press_on_return()
            .size(36.0, 36.0)
            .center()
            .radius(10.0)
            .fill(Color::TRANSPARENT)
            .hover_fill(t.sidebar_accent)
            .press_fill(t.sidebar_accent.alpha(0.85))
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut State, _tx: &mut Tx| {
                s.sidebar.rail.show_all_projects = false;
            })
            .child(icons::chevron_up(16.0, t.fg_tertiary));
        column = column.child(rail_tip(btn, collapse_label, any_open));
    }

    // 4. Ungrouped chats section (shown when ungrouped chats exist).
    if let Some(sec) = ungrouped_sec {
        let kind = RailPopoverKind::Project(None);
        let is_open = s.sidebar.rail.open_popover.as_ref() == Some(&kind);
        let is_active = here_root
            .as_deref()
            .is_some_and(|h| sec.items.iter().any(|i| i.session_id == h));
        let icon_color = if is_active || is_open {
            t.sidebar_accent_foreground
        } else {
            t.fg_secondary
        };
        let running = section_has_running(s, sec);
        let count = sec.items.len();
        let label = format!(
            "{}, {count} chat{}",
            sec.label,
            if count == 1 { "" } else { "s" }
        );
        let glyph = icons::messages_square(18.0, icon_color);
        let badge = running.then(|| running_corner_dot(&t, true));

        column = column.child(rail_icon_button(
            &t,
            kind,
            label.clone(),
            label,
            is_active,
            is_open,
            any_open,
            glyph,
            badge,
            |s: &mut State, tx: &mut Tx| on_section_click(s, RailPopoverKind::Project(None), tx),
        ));
    }

    // 5. RunningElsewhere (shown when chats are running outside the active Space).
    if running_elsewhere > 0 {
        let kind = RailPopoverKind::RunningElsewhere;
        let is_open = s.sidebar.rail.open_popover.as_ref() == Some(&kind);
        let icon_color = if is_open {
            t.sidebar_accent_foreground
        } else {
            t.fg_tertiary
        };
        let label = format!("{running_elsewhere} running elsewhere");
        let badge = Some(running_corner_dot(&t, false));

        column = column.child(rail_icon_button(
            &t,
            kind,
            label.clone(),
            label,
            false,
            is_open,
            any_open,
            icons::globe(18.0, icon_color),
            badge,
            |s: &mut State, tx: &mut Tx| on_section_click(s, RailPopoverKind::RunningElsewhere, tx),
        ));
    }

    column
}

/// Render the rail's roster-agent desk icons (`None` when no active roster agents exist).
pub fn rail_desks(s: &State, cx: &mut Cx<State>) -> Option<El> {
    if s.sidebar.desks.agents.is_empty() {
        return None;
    }
    let active_agents = active_desk_agents(&s.sidebar.desks.agents);
    if active_agents.is_empty() {
        return None;
    }

    let t = *tok(cx);
    let any_open = s.sidebar.rail.open_popover.is_some();
    let names: Vec<&str> = active_agents
        .iter()
        .map(|a| a.file.name.as_str())
        .collect();
    let monograms = desk_monograms(&names);

    let mut column = col()
        .key("sidebar/rail/desks")
        .w_full()
        .items_center()
        .gap(4.0)
        .child(
            el().key("sidebar/rail/desks-divider")
                .role("separator")
                .w(32.0)
                .h(1.0)
                .my(2.0)
                .fill(t.sidebar_border),
        );

    for (agent, monogram) in active_agents.into_iter().zip(monograms) {
        let agent_name = agent.file.name.clone();
        let display_name = if agent.file.title.trim().is_empty() {
            agent_name.clone()
        } else {
            agent.file.title.clone()
        };
        let kind = RailPopoverKind::Desk(agent_name.clone());
        let is_open = s.sidebar.rail.open_popover.as_ref() == Some(&kind);
        let is_active = is_desk_active(s, agent);
        let is_working = is_desk_working(s, agent);
        let is_opening =
            s.sidebar.desks.opening_agent.as_deref() == Some(agent_name.as_str());
        let status_word = desk_status_label(s, agent);
        let dot_color = desk_status_color(&t, s, agent);
        let label = format!("{display_name} · {status_word}");

        let text_color = if is_active || is_open {
            t.sidebar_accent_foreground
        } else {
            t.fg_secondary
        };

        let mut monogram_el = text(monogram)
            .font(text_px(12.0, 14.0, weight::SEMIBOLD))
            .color(text_color);
        if is_opening {
            monogram_el = crate::sidebar::indicators::animate_pulse(monogram_el);
        }

        let status_dot = if is_working {
            pulse_dot(6.0, dot_color)
        } else {
            el().size(6.0, 6.0).radius(9999.0).fill(dot_color)
        };
        let badge = el()
            .size(10.0, 10.0)
            .radius(9999.0)
            .fill(t.sidebar)
            .center()
            .pin(None, None, Some(3.0), Some(3.0))
            .a11y_hidden()
            .child(status_dot);

        let click_name = agent_name;
        column = column.child(rail_icon_button(
            &t,
            kind,
            label.clone(),
            label,
            is_active,
            is_open,
            any_open,
            monogram_el,
            Some(badge),
            move |s: &mut State, tx: &mut Tx| {
                close_popover(s);
                tx.cancel_wake(crate::bg::wake_keys::SIDEBAR_RAIL_HOVER);
                desks::open_desk(s, click_name.clone(), tx);
            },
        ));
    }

    Some(column)
}

/// Tick the 120 ms hover-dwell timer and 150 ms close-grace timer so hovering a rail section opens
/// its popover smoothly and crossing into the popover keeps it alive.
pub fn poll(s: &mut State, now_ms: u64) -> bool {
    let mut changed = false;

    // Never leave a rail popover or pending hover timer active if the sidebar was expanded.
    if s.sidebar.shell.open {
        let was_open = s.sidebar.rail.open_popover.is_some();
        if was_open
            || s.sidebar.rail.hover_candidate.is_some()
            || s.sidebar.rail.close_since_ms.is_some()
        {
            close_popover(s);
        }
        return was_open;
    }

    // Promote hover candidate after 120 ms dwell.
    if let Some(candidate) = s.sidebar.rail.hover_candidate.clone()
        && now_ms.saturating_sub(s.sidebar.rail.hover_since_ms) >= HOVER_DWELL_MS
    {
        s.sidebar.rail.hover_candidate = None;
        s.sidebar.rail.close_since_ms = None;
        s.sidebar.rail.pinned_open = false;
        crate::sidebar::library_popover::close_if_rail_hover(s);
        if s.sidebar.rail.open_popover.as_ref() != Some(&candidate) {
            s.sidebar.rail.open_popover = Some(candidate);
            s.sidebar.rail.expanded_subagents.clear();
            changed = true;
        }
    }

    // Close hover-opened popover after 150 ms grace once pointer leaves both trigger and surface.
    if let Some(since) = s.sidebar.rail.close_since_ms {
        let nested_open = s.sidebar.menu.open_target.is_some()
            || s.sidebar.menu.delete_confirm_id.is_some()
            || s.sidebar.list.project_menu_target.is_some()
            || s.sidebar.item.editing_id.is_some();
        if nested_open {
            s.sidebar.rail.pinned_open = true;
            s.sidebar.rail.close_since_ms = None;
        } else if s.sidebar.rail.pointer_in_trigger
            || s.sidebar.rail.pointer_in_popover
            || s.sidebar.rail.pinned_open
        {
            s.sidebar.rail.close_since_ms = None;
        } else if now_ms.saturating_sub(since) >= CLOSE_DELAY_MS {
            s.sidebar.rail.close_since_ms = None;
            if s.sidebar.rail.open_popover.take().is_some() {
                s.sidebar.rail.expanded_subagents.clear();
                changed = true;
            }
        }
    }

    let lib_changed = crate::sidebar::library_popover::poll_rail_hover(s, now_ms);
    changed || lib_changed
}

/// Earliest millisecond delta until a pending rail hover/close timer fires, or `None` when idle.
pub(crate) fn next_wake_ms(s: &State, now_ms: u64) -> Option<u64> {
    if s.sidebar.shell.open {
        return None;
    }
    let mut soonest: Option<u64> = None;
    if s.sidebar.rail.hover_candidate.is_some() {
        let rem = HOVER_DWELL_MS
            .saturating_sub(now_ms.saturating_sub(s.sidebar.rail.hover_since_ms))
            .max(1);
        soonest = Some(soonest.map_or(rem, |cur| cur.min(rem)));
    }
    if let Some(since) = s.sidebar.rail.close_since_ms {
        let rem = CLOSE_DELAY_MS
            .saturating_sub(now_ms.saturating_sub(since))
            .max(1);
        soonest = Some(soonest.map_or(rem, |cur| cur.min(rem)));
    }
    soonest
}

/// Close any open rail popover and clear pending hover/grace state.
pub fn close_popover(s: &mut State) {
    s.sidebar.rail.open_popover = None;
    s.sidebar.rail.hover_candidate = None;
    s.sidebar.rail.pinned_open = false;
    s.sidebar.rail.pointer_in_trigger = false;
    s.sidebar.rail.pointer_in_popover = false;
    s.sidebar.rail.close_since_ms = None;
    s.sidebar.rail.expanded_subagents.clear();
}
