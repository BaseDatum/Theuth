//! `ActivityGroupCard`: collapsible summary across mixed reasoning, tool calls, tool runs,
//! cell results, vision entries, and info notes; expands to every real nested item/run.
//!
//! Lane: `session-tools-core`.
//! React source: `crates/desktop/ui/src/components/chat/ActivityGroupCard.tsx`.

use std::collections::BTreeSet;

use rune::{Cx, El, col, el};

use crate::app::State;
use crate::session::code_cards::json_str;
use crate::session::message_tool::{attach_prompts, extract_tool_call_envs, result_line};
use crate::session::tool_run_card::{
    HintKind, RunHintData, RunSummary, is_job_entry, is_python_call, is_python_group,
    summarize_python_group, summarize_run, view_run_hint, view_run_toggle,
};
use crate::session::{
    ActivityItem, CardCtx, Entry, EntryKind, PromptRef, ToolStatus, message, tool_run_card,
};
use crate::theme;

/// Frozen entry point: renders an activity group spanning mixed reasoning/tool/run items.
/// Collapsed renders the summary toggle (chevron, smart mixed summary, env chips, failure badge,
/// duration, running spinner) + muted hint line; expanded renders EVERY real nested
/// `ToolRunCard` and `message::view_entry` card. Inline `prompts` always render below.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    row_key: &str,
    items: &[ActivityItem],
    prompts: &[PromptRef],
) -> El {
    let t = theme::tok(cx);

    let Some(slice) = s.session.slices.get(ctx.session_id) else {
        return attach_prompts(
            s,
            cx,
            ctx,
            el().key(format!("activity-empty:{row_key}")),
            prompts,
            &format!("activity-prompts:{row_key}"),
        );
    };

    let has_any = items.iter().any(|item| match item {
        ActivityItem::Single(idx) => slice.entries.get(*idx).is_some_and(|e| !e.removed),
        ActivityItem::Run(indices) => indices
            .iter()
            .any(|idx| slice.entries.get(*idx).is_some_and(|e| !e.removed)),
    });
    if !has_any {
        return attach_prompts(
            s,
            cx,
            ctx,
            el().key(format!("activity-empty:{row_key}")),
            prompts,
            &format!("activity-prompts:{row_key}"),
        );
    }

    let expand_key = format!("activity:{row_key}");
    let open = slice.expanded_keys.contains(&expand_key);
    let summary = summarize_activity(&slice.entries, items);

    let toggle = view_run_toggle(
        s,
        cx,
        ctx.session_id,
        &expand_key,
        &format!("activity:{row_key}"),
        open,
        &summary,
    );

    let mut card = col()
        .key(format!("activity:{row_key}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(toggle);

    if !open {
        if let Some(hint) = &summary.hint {
            card = card.child(view_run_hint(&t, hint, &format!("activity-hint:{row_key}")));
        }
    } else {
        let mut children = col()
            .key(format!("activity-body:{row_key}"))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .pl(12.0)
            .ml(8.0)
            .py(2.0)
            .border_sides([0.0, 0.0, 0.0, 2.0], t.border_subtle);

        for (idx, item) in items.iter().enumerate() {
            match item {
                ActivityItem::Run(indices) => {
                    let live: Vec<usize> = indices
                        .iter()
                        .copied()
                        .filter(|&i| slice.entries.get(i).is_some_and(|e| !e.removed))
                        .collect();
                    if !live.is_empty() {
                        children = children.child(tool_run_card::view(
                            s,
                            cx,
                            ctx,
                            &format!("{row_key}:run:{idx}"),
                            &live,
                            &[],
                        ));
                    }
                }
                ActivityItem::Single(entry_idx) => {
                    if let Some(entry) = slice.entries.get(*entry_idx).filter(|e| !e.removed) {
                        children = children.child(message::view_entry(s, cx, ctx, entry, &[]));
                    }
                }
            }
        }

        card = card.child(children);
    }

    attach_prompts(
        s,
        cx,
        ctx,
        card,
        prompts,
        &format!("activity-prompts:{row_key}"),
    )
}

/// Returns whether a transcript entry belongs inside an activity group (`isActivityItem`).
pub(crate) fn is_activity_item(entry: &Entry) -> bool {
    if entry.removed {
        return false;
    }
    matches!(
        entry.kind,
        EntryKind::Reasoning { .. }
            | EntryKind::Tool { .. }
            | EntryKind::CellResult { .. }
            | EntryKind::Vision { .. }
            | EntryKind::Info { .. }
    )
}

/// Port of `ActivityGroupCard.tsx` `summarizeActivity`: builds a concise mixed label, running
/// flag, failure count, deduplicated env chips, total duration, and single-line hint across
/// reasoning, tool runs, bare code cells, jobs, vision items, and info notes.
fn summarize_activity(entries: &[Entry], items: &[ActivityItem]) -> RunSummary {
    let mut thoughts = 0usize;
    let mut thinking_live = false;
    let mut py_cells = 0usize;
    let mut py_running = false;
    let mut tool_count = 0usize;
    let mut job_count = 0usize;
    let mut vision_count = 0usize;
    let mut note_count = 0usize;
    let mut running = false;
    let mut failed = 0usize;
    let mut envs_seen = BTreeSet::new();
    let mut envs = Vec::new();
    let mut total_reasoning_ms = 0u64;
    let mut min_start: Option<u64> = None;
    let mut max_end: Option<u64> = None;

    let mut run_labels: Vec<String> = Vec::new();
    let mut all_flat: Vec<&Entry> = Vec::new();

    for item in items {
        match item {
            ActivityItem::Run(indices) => {
                let run_entries: Vec<&Entry> = indices
                    .iter()
                    .filter_map(|&i| entries.get(i))
                    .filter(|e| !e.removed)
                    .collect();
                if run_entries.is_empty() {
                    continue;
                }
                let rs = if is_python_group(&run_entries) {
                    summarize_python_group(&run_entries)
                } else {
                    summarize_run(&run_entries)
                };
                if rs.running {
                    running = true;
                }
                failed += rs.failed;
                for env in rs.envs {
                    if envs_seen.insert(env.clone()) {
                        envs.push(env);
                    }
                }
                run_labels.push(rs.label);
                for e in run_entries {
                    record_timestamps(e, &mut min_start, &mut max_end);
                    all_flat.push(e);
                }
            }
            ActivityItem::Single(idx) => {
                let Some(e) = entries.get(*idx).filter(|e| !e.removed) else {
                    continue;
                };
                record_timestamps(e, &mut min_start, &mut max_end);
                all_flat.push(e);

                match &e.kind {
                    EntryKind::Reasoning {
                        streaming,
                        duration_ms,
                        ..
                    } => {
                        thoughts += 1;
                        if *streaming {
                            thinking_live = true;
                            running = true;
                        }
                        if let Some(ms) = duration_ms {
                            total_reasoning_ms += *ms;
                        }
                    }
                    EntryKind::Tool {
                        input,
                        status,
                        meta,
                        ..
                    } => {
                        if *status == ToolStatus::Running {
                            running = true;
                        }
                        if *status == ToolStatus::Error {
                            failed += 1;
                        }
                        for env in extract_tool_call_envs(input, meta) {
                            if envs_seen.insert(env.clone()) {
                                envs.push(env);
                            }
                        }
                        if is_python_call(e) {
                            py_cells += 1;
                            if *status == ToolStatus::Running {
                                py_running = true;
                            }
                        } else if is_job_entry(e) {
                            job_count += 1;
                        } else {
                            tool_count += 1;
                        }
                    }
                    EntryKind::CellResult { status, .. } => {
                        if status == "running" {
                            running = true;
                        } else if status == "error" || status == "failed" {
                            failed += 1;
                        }
                    }
                    EntryKind::Vision { .. } => {
                        vision_count += 1;
                    }
                    EntryKind::Info { .. }
                    | EntryKind::Advisory { .. }
                    | EntryKind::SiblingNote { .. } => {
                        note_count += 1;
                    }
                    EntryKind::Error { .. } => {
                        failed += 1;
                    }
                    _ => {}
                }
            }
        }
    }

    let mut parts: Vec<String> = Vec::new();

    if thoughts > 0 {
        if thinking_live {
            parts.push("Thinking\u{2026}".to_owned());
        } else if thoughts == 1 {
            parts.push("Thought".to_owned());
        } else {
            parts.push(format!("Thought \u{00d7}{thoughts}"));
        }
    }

    if py_cells > 0 {
        if py_running {
            parts.push(if py_cells == 1 {
                "Running code".to_owned()
            } else {
                format!("Running {py_cells} cells")
            });
        } else {
            parts.push(if py_cells == 1 {
                "Ran code".to_owned()
            } else {
                format!("Ran {py_cells} cells")
            });
        }
    }

    if !run_labels.is_empty() {
        // Keep the smart verb summaries for up to 2 runs, else collapse into total count
        if run_labels.len() <= 2 {
            parts.extend(run_labels);
        } else {
            let total_tools_in_runs = all_flat
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::Tool { .. }))
                .count();
            parts.push(format!(
                "{total_tools_in_runs} {}",
                if total_tools_in_runs == 1 {
                    "tool"
                } else {
                    "tools"
                }
            ));
        }
    }

    if tool_count > 0 {
        parts.push(format!(
            "{tool_count} {}",
            if tool_count == 1 { "tool" } else { "tools" }
        ));
    }

    if job_count > 0 {
        parts.push(format!(
            "{job_count} {}",
            if job_count == 1 { "job" } else { "jobs" }
        ));
    }

    if vision_count > 0 {
        parts.push(format!(
            "{vision_count} {}",
            if vision_count == 1 {
                "screenshot"
            } else {
                "screenshots"
            }
        ));
    }

    if note_count > 0 && parts.is_empty() {
        parts.push(format!(
            "{note_count} {}",
            if note_count == 1 { "note" } else { "notes" }
        ));
    }

    let label = if parts.is_empty() {
        "Activity".to_owned()
    } else {
        parts.join(" \u{00b7} ")
    };

    let duration_ms = match (min_start, max_end) {
        (Some(s), Some(e)) if e >= s => Some(e - s),
        _ if total_reasoning_ms > 0 => Some(total_reasoning_ms),
        _ => None,
    };

    let hint = extract_activity_hint(&all_flat, running);

    RunSummary {
        label,
        running,
        failed,
        envs,
        hint,
        duration_ms,
    }
}

fn record_timestamps(entry: &Entry, min_start: &mut Option<u64>, max_end: &mut Option<u64>) {
    if let EntryKind::Tool {
        started_ms,
        ended_ms,
        ..
    } = &entry.kind
    {
        if *started_ms > 0 {
            *min_start = Some(min_start.map_or(*started_ms, |m| m.min(*started_ms)));
        }
        if let Some(end) = *ended_ms {
            *max_end = Some(max_end.map_or(end, |m| m.max(end)));
        }
    }
}

fn extract_activity_hint(entries: &[&Entry], running: bool) -> Option<RunHintData> {
    if running {
        for e in entries.iter().rev() {
            match &e.kind {
                EntryKind::Tool {
                    name,
                    input,
                    status: ToolStatus::Running,
                    meta,
                    ..
                } => {
                    if let Some(p) = json_str(meta, &["progress", "status_text", "statusText"]) {
                        return Some(RunHintData {
                            kind: HintKind::Live,
                            text: p.to_owned(),
                        });
                    }
                    if let Some(arg) = json_str(input, &["path", "file_path", "query", "command"]) {
                        return Some(RunHintData {
                            kind: HintKind::Live,
                            text: format!("{name}: {arg}"),
                        });
                    }
                    return Some(RunHintData {
                        kind: HintKind::Live,
                        text: format!("Running {name}\u{2026}"),
                    });
                }
                EntryKind::Reasoning {
                    text,
                    streaming: true,
                    ..
                } => {
                    if let Some(line) = text.lines().rev().map(str::trim).find(|l| !l.is_empty()) {
                        return Some(RunHintData {
                            kind: HintKind::Live,
                            text: line.to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
        return None;
    }

    // Completed: surface any failure first
    for e in entries.iter().rev() {
        match &e.kind {
            EntryKind::Tool {
                name,
                output,
                status: ToolStatus::Error,
                ..
            } => {
                let line = result_line(output.as_ref(), ToolStatus::Error)
                    .unwrap_or_else(|| format!("{name} failed"));
                return Some(RunHintData {
                    kind: HintKind::Error,
                    text: line,
                });
            }
            EntryKind::Error { message, .. } if !message.is_empty() => {
                return Some(RunHintData {
                    kind: HintKind::Error,
                    text: message.clone(),
                });
            }
            _ => {}
        }
    }

    // Otherwise last tool result line or reasoning snippet
    for e in entries.iter().rev() {
        match &e.kind {
            EntryKind::Tool { output, status, .. } => {
                if let Some(line) = result_line(output.as_ref(), *status) {
                    return Some(RunHintData {
                        kind: HintKind::Ok,
                        text: line,
                    });
                }
            }
            EntryKind::Reasoning { text, .. } => {
                if let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) {
                    return Some(RunHintData {
                        kind: HintKind::Ok,
                        text: line.to_owned(),
                    });
                }
            }
            _ => {}
        }
    }

    None
}
