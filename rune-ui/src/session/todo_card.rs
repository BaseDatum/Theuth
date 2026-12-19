//! Todo list card (`TodoCard`): collapsible header with completed/total count,
//! progress bar, and expanded checklist with status icons and priority pills.
//!
//! Lane: `session-approvals`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/TodoCard.tsx`
//! - `crates/desktop/ui/src/components/chat/BackgroundCard.tsx`

#![allow(dead_code)]

use rune::{Cursor, Cx, El, LoopSpec, Tx, col, el, row, text};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, TodoItem};
use crate::theme::{radius, sp, text_px, text_xs, tok, weight};

/// Normalized checklist row extracted from a tool entry or `SessionSlice::todos`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedTodo {
    pub id: String,
    pub content: String,
    pub status: TodoStatusKind,
    pub priority: Option<String>,
    pub reason: Option<String>,
}

/// Canonical status values matching `TodoCard.tsx` (`pending`, `in_progress`, `done`/`completed`,
/// `dropped`/`cancelled`, `blocked`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TodoStatusKind {
    Pending,
    InProgress,
    Completed,
    Cancelled,
    Blocked,
}

impl TodoStatusKind {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "in_progress" | "in-progress" | "active" | "running" | "working" => Self::InProgress,
            "done" | "completed" | "complete" | "finished" => Self::Completed,
            "dropped" | "cancelled" | "canceled" | "skipped" => Self::Cancelled,
            "blocked" | "waiting" => Self::Blocked,
            _ => Self::Pending,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

/// Summary statistics for a todo list header (`summarize` in `TodoCard.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TodoSummary {
    pub done: usize,
    pub total: usize,
    pub active_label: Option<String>,
    pub label: String,
    pub all_done: bool,
    pub has_in_progress: bool,
}

/// Computes the header summary matching `TodoCard.tsx`'s `summarize`.
pub fn summarize(items: &[ParsedTodo]) -> TodoSummary {
    let total = items
        .iter()
        .filter(|i| i.status != TodoStatusKind::Cancelled)
        .count();
    let done = items
        .iter()
        .filter(|i| i.status == TodoStatusKind::Completed)
        .count();
    let active = items
        .iter()
        .find(|i| i.status == TodoStatusKind::InProgress);
    let active_label = active.map(|a| a.content.clone());
    let has_in_progress = active.is_some();
    let all_done = total > 0 && done >= total;

    let label = if items.is_empty() {
        "No tasks".to_owned()
    } else if all_done {
        format!("{done}/{total} done")
    } else if let Some(ref cur) = active_label {
        format!("{done}/{total} · {cur}")
    } else {
        format!("{done}/{total} done")
    };

    TodoSummary {
        done,
        total,
        active_label,
        label,
        all_done,
        has_in_progress,
    }
}

/// Extract normalized todo items from a `Tool` entry's input/output JSON, falling back
/// to the session slice's live `todos` vector if the entry carries no inline list.
pub fn parse_todos_from_entry(entry: &Entry, fallback: &[TodoItem]) -> Vec<ParsedTodo> {
    if let EntryKind::Tool { input, output, .. } = &entry.kind {
        // Prefer structured array in `input.todos` / `input.items`, then `output`.
        for candidate in [
            input.get("todos"),
            input.get("items"),
            input.get("tasks"),
            output.as_ref().and_then(|o| o.get("todos")),
            output.as_ref().and_then(|o| o.get("items")),
            output.as_ref().and_then(|o| o.get("tasks")),
        ] {
            if let Some(arr) = candidate.and_then(Value::as_array) {
                let parsed = parse_todo_array(arr);
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
        // Check if `input` itself is an array or `output` is a JSON-encoded string.
        if let Some(arr) = input.as_array() {
            let parsed = parse_todo_array(arr);
            if !parsed.is_empty() {
                return parsed;
            }
        }
        if let Some(raw) = output.as_ref().and_then(Value::as_str) {
            if let Ok(val) = serde_json::from_str::<Value>(raw) {
                if let Some(arr) = val
                    .get("todos")
                    .or_else(|| val.get("items"))
                    .and_then(Value::as_array)
                    .or_else(|| val.as_array())
                {
                    let parsed = parse_todo_array(arr);
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }
        }
    }

    fallback
        .iter()
        .map(|item| ParsedTodo {
            id: item.id.clone(),
            content: item.content.clone(),
            status: TodoStatusKind::parse(&item.status),
            priority: item.priority.clone(),
            reason: None,
        })
        .collect()
}

fn parse_todo_array(arr: &[Value]) -> Vec<ParsedTodo> {
    arr.iter()
        .enumerate()
        .filter_map(|(idx, item)| {
            let obj = item.as_object()?;
            let content = obj
                .get("content")
                .or_else(|| obj.get("text"))
                .or_else(|| obj.get("title"))
                .or_else(|| obj.get("task"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            if content.is_empty() {
                return None;
            }
            let id = obj
                .get("id")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_else(|| format!("todo-{idx}"));
            let status_str = obj
                .get("status")
                .or_else(|| obj.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let priority = obj
                .get("priority")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let reason = obj
                .get("reason")
                .or_else(|| obj.get("note"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            Some(ParsedTodo {
                id,
                content,
                status: TodoStatusKind::parse(status_str),
                priority,
                reason,
            })
        })
        .collect()
}

/// Optional status note shown under a dropped or blocked todo item (`note` in `TodoCard.tsx`).
fn item_note(item: &ParsedTodo) -> Option<String> {
    if let Some(ref r) = item.reason {
        return Some(r.clone());
    }
    match item.status {
        TodoStatusKind::Blocked => Some("blocked".to_owned()),
        _ => None,
    }
}

/// Frozen seam: render a `TodoCard` for a transcript tool entry (or fallback live todos).
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let fallback: &[TodoItem] = s
        .session
        .slices
        .get(ctx.session_id)
        .map(|sl| sl.todos.as_slice())
        .unwrap_or(&[]);
    let items = parse_todos_from_entry(entry, fallback);
    let toggle_key = format!("todo:{}", entry.id);
    view_card_inner(s, cx, ctx.session_id, &toggle_key, &items, ctx.compact)
}

/// Renders the live background `TodoCard` pinned above the composer when `SessionSlice::todos`
/// is non-empty (mirrors `BackgroundArea` + `TodoCard.tsx`).
pub fn view_background(s: &State, cx: &mut Cx<State>, session_id: &str) -> Option<El> {
    let slice = s.session.slices.get(session_id)?;
    if slice.todos.is_empty() {
        return None;
    }
    let items: Vec<ParsedTodo> = slice
        .todos
        .iter()
        .map(|item| ParsedTodo {
            id: item.id.clone(),
            content: item.content.clone(),
            status: TodoStatusKind::parse(&item.status),
            priority: item.priority.clone(),
            reason: None,
        })
        .collect();
    let toggle_key = format!("todo-bg:{session_id}");
    Some(view_card_inner(s, cx, session_id, &toggle_key, &items, false))
}

fn view_card_inner(
    s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    toggle_key: &str,
    items: &[ParsedTodo],
    compact: bool,
) -> El {
    let t = tok(cx);
    let summary = summarize(items);

    // Default open while work remains; collapsed once all done unless toggled.
    let toggled = s
        .session
        .slices
        .get(session_id)
        .is_some_and(|sl| sl.expanded_keys.contains(toggle_key));
    let expanded = if summary.all_done { toggled } else { !toggled };

    let ratio = if summary.total == 0 {
        0.0
    } else {
        (summary.done as f32 / summary.total as f32).clamp(0.0, 1.0)
    };

    let sid = session_id.to_owned();
    let tkey = toggle_key.to_owned();
    let header_key = format!("{toggle_key}/header");

    let header_icon = if summary.all_done {
        icons::check_circle_2(14.0, t.status_success_fg)
    } else if summary.has_in_progress {
        icons::loader_2(14.0, t.fg_accent).looping(LoopSpec::rotation(1.0).essential(true))
    } else {
        icons::check_circle_2(14.0, t.fg_secondary)
    };

    let chevron = if expanded {
        icons::chevron_down(14.0, t.fg_tertiary)
    } else {
        icons::chevron_right(14.0, t.fg_tertiary)
    };

    let progress_fill_color = if summary.all_done {
        t.status_success_fg
    } else {
        t.fg_accent
    };

    let progress_track_w = if compact { 44.0 } else { 64.0 };
    let progress_bar = el()
        .w(progress_track_w)
        .h(5.0)
        .radius(radius::FULL)
        .fill(t.bg_layer_2)
        .clip_rounded(radius::FULL)
        .shrink_by(0.0)
        .child(
            el()
                .w(progress_track_w * ratio)
                .h(5.0)
                .radius(radius::FULL)
                .fill(progress_fill_color),
        );

    let count_pill = el()
        .px(6.0)
        .py(1.0)
        .radius(radius::FULL)
        .fill(if summary.all_done {
            t.status_success_bg
        } else {
            t.bg_layer_2
        })
        .shrink_by(0.0)
        .child(
            text(format!("{}/{}", summary.done, summary.total))
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(if summary.all_done {
                    t.status_success_fg
                } else {
                    t.fg_secondary
                }),
        );

    let header_title_row = row()
        .items_center()
        .gap(6.0)
        .min_w(0.0)
        .grow(1.0)
        .child(header_icon.shrink_by(0.0))
        .child(
            text("Tasks")
                .font(text_xs(weight::SEMIBOLD))
                .color(t.fg_primary)
                .shrink_by(0.0),
        )
        .child(
            text(if let Some(ref active) = summary.active_label {
                format!("· {active}")
            } else if summary.all_done {
                "· All done".to_owned()
            } else {
                String::new()
            })
            .font(text_xs(weight::NORMAL))
            .color(t.fg_secondary)
            .min_w(0.0)
            .grow(1.0)
            .truncate_fade(),
        );

    let header = row()
        .key(header_key)
        .w_full()
        .min_w(0.0)
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(sp(3.0))
        .py(sp(2.0))
        .hover_fill(t.bg_layer_2.alpha(0.45))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .press_on_return()
        .label(format!("Tasks: {}", summary.label))
        .on_press(move |s: &mut State, tx: &mut Tx| {
            if let Some(sl) = s.session.slices.get_mut(&sid) {
                if !sl.expanded_keys.remove(&tkey) {
                    sl.expanded_keys.insert(tkey.clone());
                }
                tx.instant();
            }
        })
        .child(header_title_row)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .shrink_by(0.0)
                .child(progress_bar)
                .child(count_pill)
                .child(chevron.shrink_by(0.0)),
        );

    let mut card = col()
        .key(toggle_key.to_owned())
        .w_full()
        .min_w(0.0)
        .radius(radius::MD)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_default)
        .clip_rounded(radius::MD)
        .child(header);

    if expanded {
        let mut body = col()
            .w_full()
            .min_w(0.0)
            .px(sp(3.0))
            .py(sp(2.0))
            .gap(6.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

        if items.is_empty() {
            body = body.child(
                text("No tasks in list.")
                    .font(text_xs(weight::NORMAL))
                    .color(t.fg_tertiary),
            );
        } else {
            for (idx, item) in items.iter().enumerate() {
                body = body.child(render_todo_row(cx, toggle_key, idx, item));
            }
        }

        card = card.child(body);
    }

    card
}

fn render_todo_row(cx: &Cx<State>, prefix: &str, idx: usize, item: &ParsedTodo) -> El {
    let t = tok(cx);

    let status_icon = match item.status {
        TodoStatusKind::Completed => icons::check_circle_2(13.0, t.status_success_fg),
        TodoStatusKind::InProgress => icons::loader_2(13.0, t.fg_accent)
            .looping(LoopSpec::rotation(1.0).essential(true)),
        TodoStatusKind::Cancelled => icons::circle_x(13.0, t.fg_tertiary),
        TodoStatusKind::Blocked => icons::alert_circle(13.0, t.status_warning_fg),
        TodoStatusKind::Pending => icons::circle(13.0, t.fg_tertiary),
    };

    let text_color = match item.status {
        TodoStatusKind::Completed | TodoStatusKind::Cancelled => t.fg_tertiary,
        TodoStatusKind::Blocked => t.fg_secondary,
        TodoStatusKind::InProgress | TodoStatusKind::Pending => t.fg_primary,
    };

    let font_weight = match item.status {
        TodoStatusKind::InProgress => weight::MEDIUM,
        _ => weight::NORMAL,
    };

    let mut content_el = text(item.content.clone())
        .font(text_xs(font_weight))
        .color(text_color)
        .w_full()
        .wrap();

    if item.status == TodoStatusKind::Cancelled {
        let byte_len = item.content.len();
        content_el = content_el.strike(0, byte_len, Some(t.fg_tertiary));
    }

    let mut text_col = col()
        .min_w(0.0)
        .grow(1.0)
        .gap(2.0)
        .child(content_el);

    if let Some(note) = item_note(item) {
        text_col = text_col.child(
            text(note)
                .font(text_px(11.0, 14.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .w_full()
                .wrap(),
        );
    }

    let mut item_row = row()
        .key(format!("{prefix}/item/{idx}/{}", item.id))
        .w_full()
        .min_w(0.0)
        .items_start()
        .gap(8.0)
        .child(el().pt(1.5).shrink_by(0.0).child(status_icon))
        .child(text_col);

    if let Some(ref priority) = item.priority {
        item_row = item_row.child(render_priority_pill(cx, priority));
    }

    item_row
}

fn render_priority_pill(cx: &Cx<State>, priority: &str) -> El {
    let t = tok(cx);
    let lower = priority.to_ascii_lowercase();
    let (bg, fg, border) = match lower.as_str() {
        "high" | "urgent" | "critical" | "p0" | "p1" => (
            t.status_danger_bg,
            t.status_danger_fg,
            t.status_danger_border.alpha(0.35),
        ),
        "medium" | "normal" | "p2" => (
            t.status_warning_bg,
            t.status_warning_fg,
            t.status_warning_border.alpha(0.35),
        ),
        _ => (t.bg_layer_2, t.fg_tertiary, t.border_subtle),
    };

    el()
        .px(6.0)
        .py(1.0)
        .radius(radius::FULL)
        .fill(bg)
        .border(1.0, border)
        .shrink_by(0.0)
        .self_start()
        .child(
            text(lower)
                .font(text_px(10.0, 14.0, weight::MEDIUM))
                .color(fg),
        )
}
