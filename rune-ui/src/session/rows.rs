//! Transcript row folding: `Entry[]` + pending prompts -> `Row[]`
//! (`ToolRunCard` runs, `ActivityGroupCard` groups, time gaps, prompt/group/batch/form interleaving).
//! Lane: `session-store`.
//! React source: `crates/desktop/ui/src/components/chat/{rows,activity-key,artifactGroups}.ts`,
//! `ToolRunCard.tsx`, `ActivityGroupCard.tsx`, `lib/tool-runs.ts`.

#![allow(dead_code, unused_variables)]

use std::collections::{BTreeMap, BTreeSet};

use crate::session::describe::{GAP_MS, gap_label_ms};
use crate::session::{
    ActivityItem, Entry, EntryKind, PendingApproval, PendingAsk, PendingElementForm,
    PendingSecret, PromptKind, PromptRef, Row, ToolStatus,
};

/// Options controlling row folding and subagent attribution.
#[derive(Clone, Debug, Default)]
pub struct BuildRowsOptions<'a> {
    /// Current session id (used to attribute subagent prompts via `from: Some(...)`).
    pub session_id: Option<&'a str>,
    /// Current wall clock ms for relative gap labels (`Yesterday · HH:MM`, etc.).
    pub now_ms: u64,
    /// Optional map of child session id -> peer name for subagent prompt badges.
    pub child_names: Option<&'a BTreeMap<String, String>>,
    /// Whether consecutive foldable tools/activity should be collapsed into `Run` / `Activity`.
    /// Defaults to `true`.
    pub collapse: bool,
}

impl<'a> BuildRowsOptions<'a> {
    pub fn for_session(session_id: &'a str, now_ms: u64) -> Self {
        Self {
            session_id: Some(session_id),
            now_ms,
            child_names: None,
            collapse: true,
        }
    }
}

/// Fold `entries` + pending prompts into virtualized transcript `Row`s.
/// Frozen seam signature.
pub fn build_rows(
    entries: &[Entry],
    approvals: &[&PendingApproval],
    asks: &[&PendingAsk],
    secrets: &[&PendingSecret],
    forms: &[&PendingElementForm],
) -> Vec<Row> {
    let now_ms = crate::composer_meta::money::now_ms();
    let opts = BuildRowsOptions {
        session_id: None,
        now_ms,
        child_names: None,
        collapse: true,
    };
    build_rows_with_options(entries, approvals, asks, secrets, forms, &opts)
}

/// Fold `entries` + pending prompts into virtualized transcript `Row`s with full options.
pub fn build_rows_with_options(
    entries: &[Entry],
    approvals: &[&PendingApproval],
    asks: &[&PendingAsk],
    secrets: &[&PendingSecret],
    forms: &[&PendingElementForm],
    opts: &BuildRowsOptions<'_>,
) -> Vec<Row> {
    // 1. Index existing tool call_ids -> entry index so inline prompts can attach to their tool row.
    let mut call_id_to_entry: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, e) in entries.iter().enumerate() {
        if let EntryKind::Tool { call_id, .. } = &e.kind {
            if !call_id.is_empty() {
                call_id_to_entry.insert(call_id.as_str(), idx);
            }
        }
    }

    // 2. Partition prompts into:
    //    - inline (attached to a specific entry_idx via call_id)
    //    - grouped approvals (`Row::Group` by group_id)
    //    - batched secrets / secret-read approvals (`Row::Batch` by batch_id)
    //    - loose / subagent prompts (`Row::Prompt`)
    let mut attached: BTreeMap<usize, Vec<PromptRef>> = BTreeMap::new();
    let mut group_ids: Vec<String> = Vec::new();
    let mut seen_groups: BTreeSet<String> = BTreeSet::new();
    let mut batch_ids: Vec<String> = Vec::new();
    let mut seen_batches: BTreeSet<String> = BTreeSet::new();
    let mut loose_prompts: Vec<(PromptRef, Option<String>)> = Vec::new();

    let resolve_from = |prompt_session: &str| -> Option<String> {
        let cur = opts.session_id?;
        if prompt_session.is_empty() || prompt_session == cur {
            return None;
        }
        if let Some(names) = opts.child_names {
            if let Some(name) = names.get(prompt_session) {
                return Some(name.clone());
            }
        }
        let short: String = prompt_session.chars().take(8).collect();
        Some(short)
    };

    for a in approvals {
        // Secret-read approval batch takes precedence over approval group (`secret-batch-core.ts`).
        if let Some(bid) = approval_secret_batch_id(a) {
            if seen_batches.insert(bid.clone()) {
                batch_ids.push(bid);
            }
            continue;
        }
        if let Some(gid) = &a.group_id {
            if !gid.is_empty() {
                if seen_groups.insert(gid.clone()) {
                    group_ids.push(gid.clone());
                }
                continue;
            }
        }
        let pref = PromptRef {
            kind: PromptKind::Approval,
            id: a.id.clone(),
            call_id: a.call_id.clone(),
        };
        if let Some(cid) = a.call_id.as_deref() {
            if let Some(&eidx) = call_id_to_entry.get(cid) {
                attached.entry(eidx).or_default().push(pref);
                continue;
            }
        }
        loose_prompts.push((pref, resolve_from(&a.session_id)));
    }

    for ask in asks {
        let pref = PromptRef {
            kind: PromptKind::Ask,
            id: ask.id.clone(),
            call_id: ask.call_id.clone(),
        };
        if let Some(cid) = ask.call_id.as_deref() {
            if let Some(&eidx) = call_id_to_entry.get(cid) {
                attached.entry(eidx).or_default().push(pref);
                continue;
            }
        }
        loose_prompts.push((pref, resolve_from(&ask.session_id)));
    }

    for sec in secrets {
        if let Some(bid) = &sec.batch_id {
            if !bid.is_empty() {
                if seen_batches.insert(bid.clone()) {
                    batch_ids.push(bid.clone());
                }
                continue;
            }
        }
        let pref = PromptRef {
            kind: if sec.is_unlock {
                PromptKind::Unlock
            } else {
                PromptKind::Secret
            },
            id: sec.id.clone(),
            call_id: sec.call_id.clone(),
        };
        if let Some(cid) = sec.call_id.as_deref() {
            if let Some(&eidx) = call_id_to_entry.get(cid) {
                attached.entry(eidx).or_default().push(pref);
                continue;
            }
        }
        loose_prompts.push((pref, resolve_from(&sec.session_id)));
    }

    // 3. Build intermediate rows with time gaps and ToolRun folding.
    let mut pass1: Vec<Row> = Vec::with_capacity(entries.len() + 8);
    let mut prev_ts: Option<u64> = None;
    let mut i = 0;

    while i < entries.len() {
        let entry = &entries[i];

        // Emit time gap divider when adjacent timestamped entries are >= GAP_MS apart.
        if let (Some(p_ts), cur_ts) = (prev_ts, entry.ts_ms) {
            if p_ts > 0 && cur_ts > p_ts && cur_ts - p_ts >= GAP_MS {
                if let Some(label) = gap_label_ms(p_ts, cur_ts, opts.now_ms) {
                    pass1.push(Row::Gap {
                        key: format!("gap:{}", entry.id),
                        label,
                    });
                }
            }
        }
        if entry.ts_ms > 0 {
            prev_ts = Some(entry.ts_ms);
        }

        // Never fold removed tombstones; preserve them as standalone `Row::Entry`.
        if entry.removed {
            let prompts = attached.remove(&i).unwrap_or_default();
            pass1.push(Row::Entry {
                key: entry_row_key(entry),
                entry_idx: i,
                prompts,
            });
            i += 1;
            continue;
        }

        // Consecutive foldable tool calls -> `Row::Run` (when collapse is on and count >= 2).
        if opts.collapse && folds_tool(entry) {
            let start = i;
            let mut run_indices = vec![i];
            let mut run_prompts = attached.remove(&i).unwrap_or_default();
            let mut last_ts = entry.ts_ms;
            let first_is_py = is_python_call_entry(entry);
            i += 1;

            while i < entries.len() {
                let next = &entries[i];
                if next.removed {
                    break;
                }
                // Break run on time gap >= GAP_MS.
                if last_ts > 0 && next.ts_ms > last_ts && next.ts_ms - last_ts >= GAP_MS {
                    break;
                }
                // Adopt `CellResult` immediately following a python call into the same run.
                let adopt_cell = first_is_py && matches!(next.kind, EntryKind::CellResult { .. });
                if !folds_tool(next) && !adopt_cell {
                    break;
                }
                // Keep python groups separate from non-python tool runs (matching `ToolRunCard.tsx`).
                if !adopt_cell && is_python_call_entry(next) != first_is_py {
                    break;
                }
                run_indices.push(i);
                if let Some(ps) = attached.remove(&i) {
                    run_prompts.extend(ps);
                }
                if next.ts_ms > 0 {
                    last_ts = next.ts_ms;
                    prev_ts = Some(next.ts_ms);
                }
                i += 1;
            }

            if run_indices.len() >= 2 {
                pass1.push(Row::Run {
                    key: format!("run:{}", entries[start].id),
                    entry_indices: run_indices,
                    prompts: run_prompts,
                });
            } else {
                pass1.push(Row::Entry {
                    key: entry_row_key(&entries[start]),
                    entry_idx: start,
                    prompts: run_prompts,
                });
            }
            continue;
        }

        let prompts = attached.remove(&i).unwrap_or_default();
        pass1.push(Row::Entry {
            key: entry_row_key(entry),
            entry_idx: i,
            prompts,
        });
        i += 1;
    }

    // 4. Fold consecutive non-prose items (`Row::Entry` of activity kind or `Row::Run`) into `Row::Activity`.
    let mut rows = if opts.collapse {
        fold_activity(entries, pass1)
    } else {
        pass1
    };

    // 5. Append active approval groups, secret batches, loose/subagent prompts, and element forms.
    for gid in group_ids {
        rows.push(Row::Group {
            key: format!("group:{gid}"),
            group_id: gid,
        });
    }

    for bid in batch_ids {
        rows.push(Row::Batch {
            key: format!("batch:{bid}"),
            batch_id: bid,
        });
    }

    for (prompt, from) in loose_prompts {
        let prefix = match prompt.kind {
            PromptKind::Approval => "approval",
            PromptKind::Ask => "ask",
            PromptKind::Secret => "secret",
            PromptKind::Unlock => "unlock",
        };
        let key = format!("prompt:{prefix}:{}", prompt.id);
        rows.push(Row::Prompt { key, prompt, from });
    }

    for f in forms {
        let from = resolve_from(&f.session_id);
        rows.push(Row::Form {
            key: format!("form:{}", f.id),
            form_id: f.id.clone(),
            from,
        });
    }

    rows
}

/// Extract secret-read batch id from a `PendingApproval`'s detail JSON if present.
pub fn approval_secret_batch_id(a: &PendingApproval) -> Option<String> {
    a.detail
        .get("batch_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Stable key for an individual entry row.
pub fn entry_row_key(entry: &Entry) -> String {
    format!("entry:{}", entry.id)
}

/// Stable key accessor for any `Row`.
pub fn row_key(row: &Row) -> &str {
    match row {
        Row::Entry { key, .. }
        | Row::Run { key, .. }
        | Row::Activity { key, .. }
        | Row::Prompt { key, .. }
        | Row::Batch { key, .. }
        | Row::Group { key, .. }
        | Row::Form { key, .. }
        | Row::Gap { key, .. } => key.as_str(),
    }
}

/// Stable identity key for an activity group (`components/chat/activity-key.ts`).
pub fn activity_key(entries: &[Entry], items: &[ActivityItem]) -> String {
    match items.first() {
        Some(ActivityItem::Single(idx)) => entries
            .get(*idx)
            .map(|e| format!("activity:{}", e.id))
            .unwrap_or_else(|| "activity:empty".to_owned()),
        Some(ActivityItem::Run(indices)) => indices
            .first()
            .and_then(|idx| entries.get(*idx))
            .map(|e| format!("activity:{}", e.id))
            .unwrap_or_else(|| "activity:empty".to_owned()),
        None => "activity:empty".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// ToolRun & ActivityGroup predicates (`ToolRunCard.tsx`, `ActivityGroupCard.tsx`)
// ---------------------------------------------------------------------------

/// Whether a tool call renders as a standalone deliverable card (never folded into a run/activity).
pub fn is_deliverable_tool(name: &str, input: &serde_json::Value, meta: &serde_json::Value) -> bool {
    if matches!(
        name,
        "show"
            | "show_file"
            | "show_note"
            | "show_diff"
            | "show_web"
            | "show_view"
            | "show_deck"
            | "show_pty"
            | "show_window"
            | "show_desktop"
            | "show_whiteboard"
            | "page_preview"
            | "app"
            | "secret_show"
            | "share_publish"
            | "ask_user"
            | "browser_show_element"
            | "render_visual"
            | "model_render"
            | "scene3d_build"
            | "typst_render"
    ) {
        return true;
    }
    // `doc_create { kind: "board" }` renders as a standalone `BoardCard`.
    if name == "doc_create"
        && input.get("kind").and_then(|v| v.as_str()) == Some("board")
    {
        return true;
    }
    // Any tool with an attached artifact, MCP App view, or output media files stays standalone.
    if meta.get("artifact").is_some_and(|v| !v.is_null())
        || meta.get("mcp_app").is_some_and(|v| !v.is_null())
    {
        return true;
    }
    if meta
        .get("files")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| !arr.is_empty())
    {
        return true;
    }
    false
}

/// Whether a tool call is a background job (`JobCard` — never folded into a run).
pub fn is_job_tool(name: &str, meta: &serde_json::Value) -> bool {
    if name == "start" {
        return true;
    }
    meta.get("job").is_some_and(|v| !v.is_null())
}

/// Whether a tool call is a Python/cell execution call.
pub fn is_python_call(name: &str) -> bool {
    matches!(name, "python" | "theuth_python" | "exec_python" | "cell")
}

pub fn is_python_call_entry(entry: &Entry) -> bool {
    matches!(&entry.kind, EntryKind::Tool { name, .. } if is_python_call(name))
}

/// Whether a `ToolRun` is a pure Python group (`ToolRunCard.tsx` `isPythonGroup`).
pub fn is_python_group(entries: &[Entry], indices: &[usize]) -> bool {
    !indices.is_empty()
        && indices.iter().all(|&idx| {
            entries.get(idx).is_some_and(|e| {
                matches!(&e.kind, EntryKind::Tool { name, .. } if is_python_call(name))
                    || matches!(e.kind, EntryKind::CellResult { .. })
            })
        })
}

/// Whether a tool entry can fold into a `Row::Run` (`ToolRunCard.tsx` `foldsTool`).
pub fn folds_tool(entry: &Entry) -> bool {
    if entry.removed {
        return false;
    }
    match &entry.kind {
        EntryKind::Tool { name, input, meta, .. } => {
            !is_deliverable_tool(name, input, meta) && !is_job_tool(name, meta)
        }
        _ => false,
    }
}

/// Whether a `Peer` entry's sender is a quiet background/job/reminder update (`peer-identity.ts` `labelKind`).
pub fn peer_label_kind(sender: &str) -> Option<&'static str> {
    if sender.starts_with("job j")
        || (sender.starts_with('j')
            && sender[1..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .count()
                > 0
            && (sender.contains(" · ") || sender.contains(" idle")))
    {
        return Some("job");
    }
    if sender.to_ascii_lowercase().starts_with("reminder r") {
        return Some("reminder");
    }
    None
}

/// Whether an entry is a non-prose activity item eligible for `Row::Activity` folding
/// (`ActivityGroupCard.tsx` `isActivityItem`).
pub fn is_activity_entry(entry: &Entry) -> bool {
    if entry.removed {
        return false;
    }
    match &entry.kind {
        EntryKind::Reasoning { .. } => true,
        EntryKind::Tool { name, input, meta, .. } => {
            !is_deliverable_tool(name, input, meta) && !is_job_tool(name, meta)
        }
        EntryKind::CellResult { .. } => true,
        EntryKind::Vision { .. } => true,
        EntryKind::Info { subtle: true, .. } => true,
        EntryKind::Peer { sender, sender_kind, .. } => {
            matches!(sender_kind.as_str(), "job" | "reminder")
                || peer_label_kind(sender).is_some()
        }
        _ => false,
    }
}

/// Fold consecutive non-prose rows/runs into `Row::Activity` (`ActivityGroupCard.tsx` `foldActivity`).
fn fold_activity(entries: &[Entry], rows: Vec<Row>) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::with_capacity(rows.len());
    let mut buf_items: Vec<ActivityItem> = Vec::new();
    let mut buf_rows: Vec<Row> = Vec::new();
    let mut buf_prompts: Vec<PromptRef> = Vec::new();

    let flush = |out: &mut Vec<Row>,
                 buf_items: &mut Vec<ActivityItem>,
                 buf_rows: &mut Vec<Row>,
                 buf_prompts: &mut Vec<PromptRef>| {
        if buf_rows.is_empty() {
            return;
        }
        if buf_rows.len() == 1 {
            // Single Run or single Entry stays unwrapped so single-item cards keep their exact UI.
            if let Some(single) = buf_rows.pop() {
                out.push(single);
            }
            buf_items.clear();
            buf_prompts.clear();
            return;
        }
        let key = activity_key(entries, buf_items);
        out.push(Row::Activity {
            key,
            items: std::mem::take(buf_items),
            prompts: std::mem::take(buf_prompts),
        });
        buf_rows.clear();
    };

    for row in rows {
        match &row {
            Row::Entry { entry_idx, prompts, .. }
                if entries.get(*entry_idx).is_some_and(is_activity_entry) =>
            {
                buf_items.push(ActivityItem::Single(*entry_idx));
                buf_prompts.extend(prompts.iter().cloned());
                buf_rows.push(row);
            }
            Row::Run { entry_indices, prompts, .. } => {
                buf_items.push(ActivityItem::Run(entry_indices.clone()));
                buf_prompts.extend(prompts.iter().cloned());
                buf_rows.push(row);
            }
            _ => {
                flush(&mut out, &mut buf_items, &mut buf_rows, &mut buf_prompts);
                out.push(row);
            }
        }
    }
    flush(&mut out, &mut buf_items, &mut buf_rows, &mut buf_prompts);
    out
}

// ---------------------------------------------------------------------------
// Run & Activity summaries (`ToolRunCard.tsx` `summarize`, `ActivityGroupCard.tsx` `summarizeActivity`)
// ---------------------------------------------------------------------------

/// Summary string for a collapsed `Row::Run` (e.g. `"3 tool calls · read_file, grep"`).
pub fn summarize_run(entries: &[Entry], indices: &[usize]) -> String {
    let mut running = 0usize;
    let mut errors = 0usize;
    let mut tool_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut total_tools = 0usize;

    for &idx in indices {
        if let Some(e) = entries.get(idx) {
            if let EntryKind::Tool { name, status, .. } = &e.kind {
                total_tools += 1;
                *tool_counts.entry(name.as_str()).or_insert(0) += 1;
                match status {
                    ToolStatus::Running => running += 1,
                    ToolStatus::Error => errors += 1,
                    _ => {}
                }
            }
        }
    }

    if total_tools == 0 {
        return format!("{} steps", indices.len());
    }

    let mut parts: Vec<String> = Vec::new();
    if is_python_group(entries, indices) {
        parts.push(format!(
            "{} Python {}",
            total_tools,
            if total_tools == 1 { "cell" } else { "cells" }
        ));
    } else if tool_counts.len() == 1 {
        let (&name, &count) = tool_counts.iter().next().unwrap();
        parts.push(format!("{count} × {name}"));
    } else {
        let mut names: Vec<(&str, usize)> = tool_counts.into_iter().collect();
        names.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        let head: Vec<&str> = names.iter().take(3).map(|(n, _)| *n).collect();
        let suffix = if names.len() > 3 {
            format!(", +{}", names.len() - 3)
        } else {
            String::new()
        };
        parts.push(format!("{total_tools} calls ({}{suffix})", head.join(", ")));
    }

    if running > 0 {
        parts.push(format!("{running} running"));
    }
    if errors > 0 {
        parts.push(format!("{errors} failed"));
    }
    parts.join(" · ")
}

/// Summary string for a collapsed `Row::Activity` (e.g. `"Thought · 4 tool calls"`).
pub fn summarize_activity(entries: &[Entry], items: &[ActivityItem]) -> String {
    let mut thoughts = 0usize;
    let mut thought_ms: u64 = 0;
    let mut tools = 0usize;
    let mut running = 0usize;
    let mut errors = 0usize;
    let mut notes = 0usize;

    let mut visit = |idx: usize| {
        let Some(e) = entries.get(idx) else { return };
        match &e.kind {
            EntryKind::Reasoning { duration_ms, streaming, .. } => {
                thoughts += 1;
                if let Some(ms) = duration_ms {
                    thought_ms = thought_ms.saturating_add(*ms);
                }
                if *streaming {
                    running += 1;
                }
            }
            EntryKind::Tool { status, .. } => {
                tools += 1;
                match status {
                    ToolStatus::Running => running += 1,
                    ToolStatus::Error => errors += 1,
                    _ => {}
                }
            }
            _ => {
                notes += 1;
            }
        }
    };

    for item in items {
        match item {
            ActivityItem::Single(idx) => visit(*idx),
            ActivityItem::Run(indices) => {
                for &idx in indices {
                    visit(idx);
                }
            }
        }
    }

    let mut parts = Vec::new();
    if thoughts > 0 {
        if thought_ms > 0 {
            parts.push(format!("Thought {}", crate::session::describe::fmt_thought(thought_ms)));
        } else {
            parts.push(if thoughts == 1 {
                "Thought".to_owned()
            } else {
                format!("{thoughts} thoughts")
            });
        }
    }
    if tools > 0 {
        parts.push(format!(
            "{tools} tool {}",
            if tools == 1 { "call" } else { "calls" }
        ));
    }
    if notes > 0 {
        parts.push(format!(
            "{notes} {}",
            if notes == 1 { "update" } else { "updates" }
        ));
    }
    if running > 0 {
        parts.push("working…".to_owned());
    }
    if errors > 0 {
        parts.push(format!("{errors} failed"));
    }
    if parts.is_empty() {
        "Activity".to_owned()
    } else {
        parts.join(" · ")
    }
}

// ---------------------------------------------------------------------------
// Artifact grouping (`components/chat/artifactGroups.ts`)
// ---------------------------------------------------------------------------

/// A cluster of consecutive artifact entries in a session (used by gallery/panel views).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtifactGroup {
    pub key: String,
    pub call_ids: Vec<String>,
    pub entry_indices: Vec<usize>,
}

/// Group consecutive deliverable artifact tool entries (`components/chat/artifactGroups.ts`).
pub fn group_artifacts(entries: &[Entry]) -> Vec<ArtifactGroup> {
    let mut groups: Vec<ArtifactGroup> = Vec::new();
    let mut cur_calls: Vec<String> = Vec::new();
    let mut cur_indices: Vec<usize> = Vec::new();

    for (idx, e) in entries.iter().enumerate() {
        let is_art = !e.removed
            && matches!(
                &e.kind,
                EntryKind::Tool { name, meta, .. }
                    if matches!(name.as_str(), "show" | "show_file" | "show_note" | "show_diff" | "show_web" | "show_view")
                        || meta.get("artifact").is_some_and(|v| !v.is_null())
            );
        if is_art {
            if let EntryKind::Tool { call_id, .. } = &e.kind {
                cur_calls.push(call_id.clone());
                cur_indices.push(idx);
            }
        } else if !cur_indices.is_empty() {
            let key = format!("art:{}", cur_calls[0]);
            groups.push(ArtifactGroup {
                key,
                call_ids: std::mem::take(&mut cur_calls),
                entry_indices: std::mem::take(&mut cur_indices),
            });
        }
    }
    if !cur_indices.is_empty() {
        let key = format!("art:{}", cur_calls[0]);
        groups.push(ArtifactGroup {
            key,
            call_ids: cur_calls,
            entry_indices: cur_indices,
        });
    }
    groups
}
