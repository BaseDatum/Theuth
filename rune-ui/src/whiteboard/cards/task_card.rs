//! Linked Task / Session card body.
//!
//! Ports `crates/desktop/ui/src/components/whiteboard/canvas/cards/TaskCard.tsx`,
//! `task-cards.ts`, and `tasks/helpers.ts` tone/move helpers.
//!
//! Owned by lane `whiteboard-cards`.

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::BTreeMap;

use rune::{Color, Cursor, Cx, El, Tx, col, el, row, text};

use crate::app::{Route, State, navigate};
use crate::icons;
use crate::panes::tiles::open::{open_view_from_card, talk_pane_to_keep};
use crate::rpc::ConnState;
use crate::theme::{Tok, text_px, text_xs, text_xs_mono, tok, weight};
use crate::whiteboard::lod::LodLevel;
use crate::whiteboard::model::{Card, CardKind, FrameColour};
use crate::wire::methods;
use crate::wire::types::{Owner, Priority, Task, TaskState};

// ---------------------------------------------------------------------------
// Pure helpers (ported from `TaskCard.tsx` & `tasks/helpers.ts`)
// ---------------------------------------------------------------------------

/// Short 8-char task id prefix (`#ab12cd34`).
pub fn short_id(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

/// Human-readable owner label (`@agent`, `You`, `System`).
pub fn owner_label(owner: &Owner) -> String {
    match owner {
        Owner::Agent { name } => format!("@{name}"),
        Owner::User => "You".to_string(),
        Owner::System => "System".to_string(),
    }
}

/// Human-readable task state label.
pub fn state_label(state: TaskState) -> &'static str {
    match state {
        TaskState::Backlog => "Backlog",
        TaskState::Todo => "Todo",
        TaskState::Doing => "Doing",
        TaskState::Review => "Review",
        TaskState::Blocked => "Blocked",
        TaskState::Done => "Done",
        TaskState::Cancelled => "Cancelled",
    }
}

/// Human-readable priority label.
pub fn priority_label(priority: Priority) -> &'static str {
    match priority {
        Priority::Urgent => "Urgent",
        Priority::High => "High",
        Priority::Medium => "Medium",
        Priority::Low => "Low",
    }
}

/// `(bg, fg, border)` chip palette for a `TaskState` (`STATE_TONE` in `tasks/helpers.ts`).
pub fn state_tone(state: TaskState, t: &Tok) -> (Color, Color, Color) {
    match state {
        TaskState::Doing => (t.status_info_bg, t.status_info_fg, t.status_info_border),
        TaskState::Review => (
            t.wb_violet.alpha(0.14),
            t.wb_violet,
            t.wb_violet.alpha(0.32),
        ),
        TaskState::Blocked => (
            t.status_warning_bg,
            t.status_warning_fg,
            t.status_warning_border,
        ),
        TaskState::Done => (
            t.status_success_bg,
            t.status_success_fg,
            t.status_success_border,
        ),
        TaskState::Cancelled => (
            t.status_danger_bg,
            t.status_danger_fg,
            t.status_danger_border,
        ),
        TaskState::Todo => (t.bg_layer_3, t.fg_primary, t.border_default),
        TaskState::Backlog => (t.bg_layer_2, t.fg_secondary, t.border_subtle),
    }
}

/// Foreground accent color for a `Priority` (`PRIORITY_TONE` in `tasks/helpers.ts`).
pub fn priority_color(priority: Priority, t: &Tok) -> Color {
    match priority {
        Priority::Urgent => t.status_danger_fg,
        Priority::High => t.status_warning_fg,
        Priority::Medium => t.fg_secondary,
        Priority::Low => t.fg_tertiary,
    }
}

/// Count unresolved blockers (`blockers` excluding `resolved_blockers`).
pub fn open_blockers_count(task: &Task) -> usize {
    task.blockers
        .iter()
        .filter(|b| !task.resolved_blockers.contains(b))
        .count()
}

/// Icon variant for a legal task state transition button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskMoveIcon {
    Play,
    Eye,
    Check,
    Reopen,
}

/// Legal next-state transition action (`actionsFor` in `TaskCard.tsx`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskMoveAction {
    pub label: &'static str,
    pub to: TaskState,
    pub icon: TaskMoveIcon,
}

/// Legal quick-move actions for a task in `state` (`actionsFor` in `TaskCard.tsx`).
pub fn task_moves(state: TaskState) -> &'static [TaskMoveAction] {
    match state {
        TaskState::Backlog => &[TaskMoveAction {
            label: "Queue",
            to: TaskState::Todo,
            icon: TaskMoveIcon::Play,
        }],
        TaskState::Todo => &[TaskMoveAction {
            label: "Start",
            to: TaskState::Doing,
            icon: TaskMoveIcon::Play,
        }],
        TaskState::Doing => &[TaskMoveAction {
            label: "Review",
            to: TaskState::Review,
            icon: TaskMoveIcon::Eye,
        }],
        TaskState::Review => &[
            TaskMoveAction {
                label: "Approve",
                to: TaskState::Done,
                icon: TaskMoveIcon::Check,
            },
            TaskMoveAction {
                label: "Send back",
                to: TaskState::Doing,
                icon: TaskMoveIcon::Play,
            },
        ],
        TaskState::Blocked => &[TaskMoveAction {
            label: "Unblock",
            to: TaskState::Todo,
            icon: TaskMoveIcon::Play,
        }],
        TaskState::Done | TaskState::Cancelled => &[TaskMoveAction {
            label: "Reopen",
            to: TaskState::Todo,
            icon: TaskMoveIcon::Reopen,
        }],
    }
}

fn is_closed(state: TaskState) -> bool {
    matches!(state, TaskState::Done | TaskState::Cancelled)
}

fn first_non_empty_line(s: &str) -> Option<&str> {
    s.lines().map(str::trim).find(|line| !line.is_empty())
}

// ---------------------------------------------------------------------------
// Lazy RPC cache (`methods::TaskGet` + optimistic `methods::TaskMove`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum TaskFetch {
    Loading,
    Live(Task),
    Deleted,
    Error(String),
}

thread_local! {
    static TASK_CACHE: RefCell<BTreeMap<String, TaskFetch>> = const { RefCell::new(BTreeMap::new()) };
}

fn cached_task(task_id: &str) -> Option<TaskFetch> {
    TASK_CACHE.with(|c| c.borrow().get(task_id).cloned())
}

/// Seed or update a task in the local whiteboard task-card cache (usable by events or tests).
pub fn upsert_cached_task(task: Task) {
    TASK_CACHE.with(|c| {
        c.borrow_mut().insert(task.id.clone(), TaskFetch::Live(task));
    });
}

/// Remove a task from the local cache so it re-fetches on the next frame.
pub fn invalidate_task(task_id: &str) {
    TASK_CACHE.with(|c| {
        c.borrow_mut().remove(task_id);
    });
}

fn ensure_task_loaded(s: &State, task_id: &str) {
    if task_id.is_empty() || rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let already = TASK_CACHE.with(|c| c.borrow().contains_key(task_id));
    if already {
        return;
    }
    TASK_CACHE.with(|c| {
        c.borrow_mut()
            .insert(task_id.to_string(), TaskFetch::Loading);
    });
    let rpc = s.rpc.clone();
    let id = task_id.to_string();
    rpc.call::<methods::TaskGet>((id.clone(),), move |_st, res, tx| {
        let next = match res {
            Ok(task) => TaskFetch::Live(task),
            Err(err) => {
                let msg = err.to_string();
                let lower = msg.to_ascii_lowercase();
                if lower.contains("not found") || lower.contains("deleted") {
                    TaskFetch::Deleted
                } else {
                    TaskFetch::Error(msg)
                }
            }
        };
        TASK_CACHE.with(|c| {
            c.borrow_mut().insert(id, next);
        });
        tx.instant();
    });
}

fn dispatch_task_move(s: &mut State, task_id: &str, to: TaskState, tx: &mut Tx) {
    if task_id.is_empty() {
        return;
    }
    // Optimistically reflect the move in cache so UI updates on the same frame.
    TASK_CACHE.with(|c| {
        if let Some(TaskFetch::Live(task)) = c.borrow_mut().get_mut(task_id) {
            task.state = to;
        }
    });
    tx.instant();

    if rune::is_headless() || s.conn != ConnState::Open {
        return;
    }
    let rpc = s.rpc.clone();
    let id = task_id.to_string();
    rpc.call::<methods::TaskMove>((id.clone(), to, None, None), move |_st, res, tx2| {
        if let Ok(updated) = res {
            TASK_CACHE.with(|c| {
                c.borrow_mut().insert(id, TaskFetch::Live(updated));
            });
            tx2.instant();
        }
    });
}

// ---------------------------------------------------------------------------
// Open helpers
// ---------------------------------------------------------------------------

fn resolve_host_session(s: &State) -> String {
    talk_pane_to_keep(s)
        .or_else(|| s.panes.focused.clone())
        .or_else(|| s.panes.first.clone())
        .unwrap_or_default()
}

fn open_task_in_pane(s: &mut State, task_id: &str, title: &str, tx: &mut Tx) {
    if task_id.is_empty() {
        return;
    }
    let host_session = resolve_host_session(s);
    let path = format!("/tasks/{task_id}");
    open_view_from_card(s, &path, Some(title), &host_session, tx);
    if matches!(s.route, Route::NewChat | Route::View(_)) && !s.panes.leaves.is_empty() {
        s.route = Route::Session(host_session);
    }
    tx.instant();
}

// ---------------------------------------------------------------------------
// Headless / offline fallback synthesis
// ---------------------------------------------------------------------------

struct DisplayTask {
    task_id: String,
    title: String,
    state: TaskState,
    priority: Priority,
    owner: String,
    key_label: String,
    open_blockers: usize,
    done_when: Option<String>,
    session_id: Option<String>,
}

fn parse_fallback_state(body: &str) -> TaskState {
    let lower = body.to_ascii_lowercase();
    if lower.contains("doing") || lower.contains("in progress") {
        TaskState::Doing
    } else if lower.contains("review") {
        TaskState::Review
    } else if lower.contains("blocked") {
        TaskState::Blocked
    } else if lower.contains("done") || lower.contains("complete") {
        TaskState::Done
    } else if lower.contains("cancelled") || lower.contains("canceled") {
        TaskState::Cancelled
    } else if lower.contains("backlog") {
        TaskState::Backlog
    } else {
        TaskState::Todo
    }
}

fn parse_fallback_priority(body: &str) -> Priority {
    let lower = body.to_ascii_lowercase();
    if lower.contains("urgent") {
        Priority::Urgent
    } else if lower.contains("high") {
        Priority::High
    } else if lower.contains("low") {
        Priority::Low
    } else {
        Priority::Medium
    }
}

fn parse_fallback_owner(body: &str) -> String {
    for token in body.split_whitespace() {
        if let Some(rest) = token.strip_prefix('@') {
            let clean = rest.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
            if !clean.is_empty() {
                return format!("@{clean}");
            }
        }
    }
    "Unassigned".to_string()
}

fn display_from_live(task: &Task) -> DisplayTask {
    DisplayTask {
        task_id: task.id.clone(),
        title: if task.title.trim().is_empty() {
            format!("Task #{}", short_id(&task.id))
        } else {
            task.title.clone()
        },
        state: task.state,
        priority: task.priority,
        owner: owner_label(&task.owner),
        key_label: task
            .key
            .clone()
            .filter(|k| !k.trim().is_empty())
            .unwrap_or_else(|| format!("#{}", short_id(&task.id))),
        open_blockers: open_blockers_count(task),
        done_when: task
            .done_when
            .as_deref()
            .and_then(first_non_empty_line)
            .map(str::to_owned),
        session_id: task
            .checkout
            .as_ref()
            .map(|c| c.session.clone())
            .filter(|sid| !sid.is_empty()),
    }
}

fn display_from_card(card: &Card, task_id: &str) -> DisplayTask {
    let title = if !card.title.trim().is_empty() {
        card.title.trim().to_string()
    } else if let Some(first) = first_non_empty_line(&card.body) {
        first.to_string()
    } else if !task_id.is_empty() {
        format!("Task #{}", short_id(task_id))
    } else {
        "Untitled task".to_string()
    };
    DisplayTask {
        task_id: task_id.to_string(),
        title,
        state: parse_fallback_state(&card.body),
        priority: parse_fallback_priority(&card.body),
        owner: parse_fallback_owner(&card.body),
        key_label: if task_id.is_empty() {
            "#task".to_string()
        } else {
            format!("#{}", short_id(task_id))
        },
        open_blockers: 0,
        done_when: None,
        session_id: None,
    }
}

fn card_accent(colour: Option<FrameColour>, fallback: Color, t: &Tok) -> Color {
    match colour {
        Some(FrameColour::Blue) => t.wb_blue,
        Some(FrameColour::Green) => t.wb_green,
        Some(FrameColour::Amber) => t.wb_amber,
        Some(FrameColour::Red) => t.wb_red,
        Some(FrameColour::Violet) => t.wb_violet,
        Some(FrameColour::Neutral) | None => fallback,
    }
}

fn status_pill(state: TaskState, t: &Tok) -> El {
    let (bg, fg, border) = state_tone(state, t);
    row()
        .px(6.0)
        .py(2.0)
        .gap(4.0)
        .items_center()
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .child(el().w(6.0).h(6.0).radius(999.0).fill(fg))
        .child(text(state_label(state), text_px(10.5, 14.0, weight::MEDIUM)).color(fg))
}

// ---------------------------------------------------------------------------
// Toolbar actions helper (`TaskTools` in `TaskCard.tsx`)
// ---------------------------------------------------------------------------

/// Optional action bar for a `CardKind::Task` card (used by card inspector / floating toolbar).
pub fn task_tools(s: &State, cx: &mut Cx<State>, card: &Card) -> Option<El> {
    let CardKind::Task { task_id } = &card.kind else {
        return None;
    };
    let t = tok(cx);
    let task_state = match cached_task(task_id) {
        Some(TaskFetch::Live(task)) => task.state,
        Some(TaskFetch::Deleted) => return None,
        _ => parse_fallback_state(&card.body),
    };
    let moves = task_moves(task_state);
    let title = if card.title.trim().is_empty() {
        format!("Task #{}", short_id(task_id))
    } else {
        card.title.clone()
    };

    let mut bar = row().items_center().gap(4.0);
    let open_id = task_id.clone();
    let open_title = title.clone();
    bar = bar.child(
        row()
            .key(format!("wb-task-tool-open-{}", card.id))
            .px(6.0)
            .py(3.0)
            .gap(4.0)
            .items_center()
            .radius(5.0)
            .fill(t.bg_layer_2)
            .border(1.0, t.border_subtle)
            .hover_fill(t.bg_layer_3)
            .cursor(Cursor::Pointer)
            .label("Open task")
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                open_task_in_pane(st, &open_id, &open_title, tx);
            })
            .child(icons::external_link(11.0, t.fg_secondary))
            .child(text("Open", text_px(11.0, 14.0, weight::MEDIUM)).color(t.fg_secondary)),
    );

    for mv in moves {
        let mv_id = task_id.clone();
        let to = mv.to;
        let icon = match mv.icon {
            TaskMoveIcon::Play => icons::play(11.0, t.fg_secondary),
            TaskMoveIcon::Eye => icons::eye(11.0, t.fg_secondary),
            TaskMoveIcon::Check => icons::check(11.0, t.status_success_fg),
            TaskMoveIcon::Reopen => icons::refresh_cw(11.0, t.fg_secondary),
        };
        bar = bar.child(
            row()
                .key(format!("wb-task-tool-{}-{}", card.id, mv.label))
                .px(6.0)
                .py(3.0)
                .gap(4.0)
                .items_center()
                .radius(5.0)
                .fill(t.bg_layer_2)
                .border(1.0, t.border_subtle)
                .hover_fill(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .label(mv.label)
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    dispatch_task_move(st, &mv_id, to, tx);
                })
                .child(icon)
                .child(
                    text(mv.label, text_px(11.0, 14.0, weight::MEDIUM)).color(t.fg_primary),
                ),
        );
    }

    let _ = s;
    Some(bar)
}

// ---------------------------------------------------------------------------
// Frozen seam renderer
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>, card: &Card, lod: LodLevel) -> El {
    let t = tok(cx);
    let task_id = match &card.kind {
        CardKind::Task { task_id } => task_id.as_str(),
        _ => "",
    };

    let fetch = (!task_id.is_empty()).then(|| cached_task(task_id)).flatten();

    // 1. Schematic LOD: ultra-cheap colour block + icon + single truncated title line.
    if lod == LodLevel::Schematic {
        let (title, accent) = match &fetch {
            Some(TaskFetch::Live(task)) => {
                let (_, fg, _) = state_tone(task.state, t);
                let title = if task.title.trim().is_empty() {
                    format!("Task #{}", short_id(&task.id))
                } else {
                    task.title.clone()
                };
                (title, card_accent(card.colour, fg, t))
            }
            Some(TaskFetch::Deleted) => (
                format!("Task deleted (#{})", short_id(task_id)),
                t.fg_tertiary,
            ),
            _ => {
                let fallback = display_from_card(card, task_id);
                let (_, fg, _) = state_tone(fallback.state, t);
                (fallback.title, card_accent(card.colour, fg, t))
            }
        };
        return col()
            .w_full()
            .h_full()
            .padding(10.0)
            .justify_center()
            .fill(accent.alpha(0.09))
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(icons::list_todo(15.0, accent))
                    .child(
                        text(&title, text_xs(weight::SEMIBOLD))
                            .color(t.fg_primary)
                            .truncate()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            );
    }

    // Trigger lazy RPC load in live sessions for Compact / Full.
    if !task_id.is_empty() {
        ensure_task_loaded(s, task_id);
    }

    // Handle Deleted / Loading / Error states explicitly.
    match &fetch {
        Some(TaskFetch::Deleted) => {
            return col()
                .w_full()
                .h_full()
                .padding(12.0)
                .gap(4.0)
                .justify_center()
                .fill(t.bg_layer_1)
                .dim(0.5)
                .clip_soft(0.0)
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(icons::alert_circle(13.0, t.fg_tertiary))
                        .child(
                            text("task deleted", text_xs(weight::MEDIUM)).color(t.fg_secondary),
                        ),
                )
                .child(
                    text(
                        &format!("#{}", short_id(task_id)),
                        text_xs_mono(weight::NORMAL),
                    )
                    .color(t.fg_tertiary),
                );
        }
        Some(TaskFetch::Error(msg)) if card.title.trim().is_empty() => {
            return col()
                .w_full()
                .h_full()
                .padding(12.0)
                .gap(4.0)
                .justify_center()
                .fill(t.bg_layer_1)
                .clip_soft(0.0)
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .child(icons::alert_circle(13.0, t.status_warning_fg))
                        .child(
                            text("Task unavailable", text_xs(weight::MEDIUM))
                                .color(t.status_warning_fg),
                        ),
                )
                .child(
                    text(msg, text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .max_lines(2)
                        .wrap(),
                );
        }
        Some(TaskFetch::Loading) if card.title.trim().is_empty() && card.body.trim().is_empty() => {
            return col()
                .w_full()
                .h_full()
                .padding(12.0)
                .gap(8.0)
                .fill(t.bg_layer_1)
                .clip_soft(0.0)
                .child(el().w(68.0).h(18.0).radius(999.0).fill(t.bg_layer_3))
                .child(el().w_frac(0.85).h(13.0).radius(4.0).fill(t.bg_layer_2))
                .child(el().w_frac(0.55).h(11.0).radius(4.0).fill(t.bg_layer_2));
        }
        _ => {}
    }

    let disp = match &fetch {
        Some(TaskFetch::Live(task)) => display_from_live(task),
        _ => display_from_card(card, task_id),
    };

    // 2. Compact LOD: status pill + 2-line title + owner/priority footer.
    if lod == LodLevel::Compact {
        let mut title_el = text(&disp.title, text_px(12.0, 16.5, weight::SEMIBOLD))
            .color(t.fg_primary)
            .wrap()
            .max_lines(2);
        if disp.state == TaskState::Cancelled {
            title_el = title_el.strike(0, disp.title.len(), None);
        }

        let mut root = col()
            .w_full()
            .h_full()
            .padding(10.0)
            .gap(6.0)
            .fill(t.bg_layer_1)
            .clip_soft(0.0)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(status_pill(disp.state, t))
                    .child(el().grow(1.0))
                    .child(
                        text(&disp.key_label, text_xs_mono(weight::NORMAL)).color(t.fg_tertiary),
                    ),
            )
            .child(title_el)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(6.0)
                    .child(
                        text(&disp.owner, text_px(11.0, 14.0, weight::NORMAL))
                            .color(t.fg_secondary)
                            .truncate(),
                    )
                    .child(text("·", text_px(11.0, 14.0, weight::NORMAL)).color(t.fg_tertiary))
                    .child(
                        text(
                            priority_label(disp.priority),
                            text_px(11.0, 14.0, weight::MEDIUM),
                        )
                        .color(priority_color(disp.priority, t)),
                    ),
            );
        if is_closed(disp.state) {
            root = root.dim(0.7);
        }
        return root;
    }

    // 3. Full LOD: complete 4-row TaskCard layout + click to open task/session.
    let mut row1 = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(status_pill(disp.state, t));

    if disp.open_blockers > 0 {
        let blockers_text = if disp.open_blockers == 1 {
            "1 blocker".to_string()
        } else {
            format!("{} blockers", disp.open_blockers)
        };
        row1 = row1.child(
            row()
                .px(6.0)
                .py(2.0)
                .gap(4.0)
                .items_center()
                .radius(999.0)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::hourglass(10.5, t.status_warning_fg))
                .child(
                    text(&blockers_text, text_px(10.5, 14.0, weight::MEDIUM))
                        .color(t.status_warning_fg),
                ),
        );
    }

    row1 = row1.child(el().grow(1.0));

    if !disp.task_id.is_empty() {
        let open_id = disp.task_id.clone();
        let open_title = disp.title.clone();
        row1 = row1.child(
            row()
                .key(format!("wb-task-open-{}", card.id))
                .px(5.0)
                .py(2.0)
                .gap(3.0)
                .items_center()
                .radius(5.0)
                .hover_fill(t.bg_layer_2)
                .cursor(Cursor::Pointer)
                .label("Open task in pane")
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    open_task_in_pane(st, &open_id, &open_title, tx);
                })
                .child(icons::external_link(11.0, t.fg_tertiary)),
        );
    }

    let mut title_el = text(&disp.title, text_px(13.0, 18.0, weight::SEMIBOLD))
        .color(t.fg_primary)
        .wrap()
        .max_lines(3);
    if disp.state == TaskState::Cancelled {
        title_el = title_el.strike(0, disp.title.len(), None);
    }

    let mut row3 = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(
            text(&disp.owner, text_px(11.0, 15.0, weight::MEDIUM))
                .color(t.fg_secondary)
                .truncate(),
        )
        .child(text("·", text_px(11.0, 15.0, weight::NORMAL)).color(t.fg_tertiary))
        .child(
            text(
                priority_label(disp.priority),
                text_px(11.0, 15.0, weight::MEDIUM),
            )
            .color(priority_color(disp.priority, t)),
        )
        .child(el().grow(1.0))
        .child(text(&disp.key_label, text_xs_mono(weight::NORMAL)).color(t.fg_tertiary));

    if let Some(sid) = disp.session_id.clone() {
        row3 = row3.child(
            row()
                .key(format!("wb-task-session-{}", card.id))
                .px(5.0)
                .py(1.5)
                .gap(3.0)
                .items_center()
                .radius(4.0)
                .fill(t.status_info_bg)
                .border(1.0, t.status_info_border)
                .hover_fill(t.bg_layer_3)
                .cursor(Cursor::Pointer)
                .label("Open active session")
                .press_on_return()
                .on_press(move |st: &mut State, tx: &mut Tx| {
                    navigate(st, Route::Session(sid.clone()), tx);
                })
                .child(icons::play(9.5, t.status_info_fg))
                .child(
                    text("Session", text_px(10.0, 13.0, weight::MEDIUM)).color(t.status_info_fg),
                ),
        );
    }

    let mut body = col()
        .w_full()
        .h_full()
        .padding(12.0)
        .gap(8.0)
        .fill(t.bg_layer_1)
        .clip_soft(0.0)
        .child(row1)
        .child(title_el)
        .child(el().grow(1.0))
        .child(row3);

    if let Some(done_when) = &disp.done_when {
        body = body.child(
            row()
                .w_full()
                .pt(6.0)
                .gap(5.0)
                .items_center()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(icons::circle_check(11.5, t.fg_tertiary))
                .child(
                    text(done_when, text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    if !disp.task_id.is_empty() {
        let click_id = disp.task_id.clone();
        let click_title = disp.title.clone();
        body = body
            .cursor(Cursor::Pointer)
            .on_double_press(move |st: &mut State, tx: &mut Tx| {
                open_task_in_pane(st, &click_id, &click_title, tx);
            });
    }

    if is_closed(disp.state) {
        body = body.dim(0.7);
    }
    body
}
