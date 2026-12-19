//! `ToolRunCard`: collapsed/expanded tool run grouping (`ToolRun`, `PythonGroup`, `CellCode`,
//! `RunToggle`, `RunHint`, and smart verb summarization).
//!
//! Lane: `session-tools-core`.
//! React source: `crates/desktop/ui/src/components/chat/ToolRunCard.tsx`.

use std::collections::BTreeSet;

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::Spinner;

use crate::app::State;
use crate::icons;
use crate::session::code_cards::{json_str, output_as_text};
use crate::session::job_card::{format_duration_ms, toggle_slice_key};
use crate::session::message_tool::{
    attach_prompts, code_details, extract_tool_call_envs, render_env_chips, result_line,
    short_tool_name, view_source_block,
};
use crate::session::{CardCtx, Entry, EntryKind, PromptRef, ToolStatus, message, misc_cards};
use crate::theme::{self, Tok, text_px, text_xs, text_xs_mono, weight};
use crate::theme_kit;

/// Smart summary produced for a `ToolRun` or `PythonGroup` header.
#[derive(Clone, Debug)]
pub(crate) struct RunSummary {
    pub label: String,
    pub running: bool,
    pub failed: usize,
    pub envs: Vec<String>,
    pub hint: Option<RunHintData>,
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug)]
pub(crate) struct RunHintData {
    pub kind: HintKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HintKind {
    Ok,
    Error,
    Live,
}

/// Frozen entry point: renders a grouped run of tool calls (either `PythonGroup` or `ToolRun`).
/// Collapsed shows chevron, smart verb summary, env chips, failure badge, duration, running
/// spinner, and muted result/live hint; expanded renders every **real nested card** via
/// `message::view_entry` (never a flat text list).
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    row_key: &str,
    entry_indices: &[usize],
    prompts: &[PromptRef],
) -> El {
    let entries: Vec<&Entry> = s
        .session
        .slices
        .get(ctx.session_id)
        .map(|sl| {
            entry_indices
                .iter()
                .filter_map(|&i| sl.entries.get(i))
                .filter(|e| !e.removed)
                .collect()
        })
        .unwrap_or_default();

    if entries.is_empty() {
        return attach_prompts(
            s,
            cx,
            ctx,
            el().key(format!("tool-run-empty:{row_key}")),
            prompts,
            &format!("tool-run-prompts:{row_key}"),
        );
    }

    let card = if is_python_group(&entries) {
        view_python_group(s, cx, ctx, row_key, &entries)
    } else {
        view_tool_run(s, cx, ctx, row_key, &entries)
    };

    attach_prompts(
        s,
        cx,
        ctx,
        card,
        prompts,
        &format!("tool-run-prompts:{row_key}"),
    )
}

// ---------------------------------------------------------------------------
// ToolRun
// ---------------------------------------------------------------------------

fn view_tool_run(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    row_key: &str,
    entries: &[&Entry],
) -> El {
    let t = theme::tok(cx);
    let expand_key = format!("run:{row_key}");
    let open = s
        .session
        .slices
        .get(ctx.session_id)
        .is_some_and(|sl| sl.expanded_keys.contains(&expand_key));
    let summary = summarize_run(entries);

    let toggle = view_run_toggle(
        s,
        cx,
        ctx.session_id,
        &expand_key,
        &format!("tool-run:{row_key}"),
        open,
        &summary,
    );

    let mut root = col()
        .key(format!("tool-run:{row_key}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(toggle);

    if !open {
        if let Some(hint) = &summary.hint {
            root = root.child(view_run_hint(&t, hint, &format!("tool-run-hint:{row_key}")));
        }
    } else {
        let mut children = col()
            .key(format!("tool-run-body:{row_key}"))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .pl(12.0)
            .ml(6.0)
            .py(2.0)
            .border_sides([0.0, 0.0, 0.0, 2.0], t.border_subtle);

        for entry in entries {
            children = children.child(message::view_entry(s, cx, ctx, entry, &[]));
        }
        root = root.child(children);
    }

    root
}

// ---------------------------------------------------------------------------
// PythonGroup & CellCode
// ---------------------------------------------------------------------------

fn view_python_group(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    row_key: &str,
    entries: &[&Entry],
) -> El {
    let t = theme::tok(cx);
    let expand_key = format!("run:{row_key}");
    let open = s
        .session
        .slices
        .get(ctx.session_id)
        .is_some_and(|sl| sl.expanded_keys.contains(&expand_key));
    let summary = summarize_python_group(entries);

    // Deliverables (artifacts, files, diffs, views) remain visible even when the group is collapsed.
    let deliverables: Vec<&Entry> = entries
        .iter()
        .copied()
        .filter(|e| is_deliverable(e))
        .collect();

    let toggle = view_run_toggle(
        s,
        cx,
        ctx.session_id,
        &expand_key,
        &format!("py-group:{row_key}"),
        open,
        &summary,
    );

    let mut root = col()
        .key(format!("py-group:{row_key}"))
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(toggle);

    if !open {
        if let Some(hint) = &summary.hint {
            root = root.child(view_run_hint(&t, hint, &format!("py-group-hint:{row_key}")));
        }
        for deliv in deliverables {
            root = root.child(message::view_entry(s, cx, ctx, deliv, &[]));
        }
    } else {
        let mut children = col()
            .key(format!("py-group-body:{row_key}"))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .pl(12.0)
            .ml(6.0)
            .py(2.0)
            .border_sides([0.0, 0.0, 0.0, 2.0], t.border_subtle);

        for entry in entries {
            if is_python_call(entry) {
                children = children.child(view_cell_code(s, cx, ctx, entry));
            } else if matches!(&entry.kind, EntryKind::Tool { name, .. } if name == "invoke") {
                children = children.child(misc_cards::view_invoke(s, cx, ctx, entry));
            } else {
                children = children.child(message::view_entry(s, cx, ctx, entry, &[]));
            }
        }
        root = root.child(children);
    }

    root
}

/// Collapsible `> code` cell card for `theuth_python` calls inside a `PythonGroup` (`CellCode`).
fn view_cell_code(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let EntryKind::Tool {
        call_id,
        name,
        input,
        output,
        status,
        started_ms,
        ended_ms,
        ..
    } = &entry.kind
    else {
        return el().key(format!("cell-code-empty:{}", entry.id));
    };

    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let (code, lang) = code_details(name, input)
        .unwrap_or_else(|| (json_str(input, &["code"]).unwrap_or("").to_owned(), "python".to_owned()));
    let first_line = code
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .or_else(|| code.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("code");
    let raw_output = output_as_text(output.as_ref());

    let cell_key = format!("cell-code:{}:{}", ctx.session_id, entry.id);
    let toggle_key = format!("cell-open:{}:{call_id}", ctx.session_id);
    let open = s.ui.is_open(&toggle_key);
    let tk = toggle_key.clone();

    let chevron = icons::chevron_right(11.0, t.fg_tertiary)
        .rotate(if open {
            std::f32::consts::FRAC_PI_2
        } else {
            0.0
        })
        .shrink_by(0.0);

    let mut header = row()
        .key(format!("{cell_key}:hdr"))
        .items_center()
        .gap(6.0)
        .w_full()
        .min_w(0.0)
        .px(9.0)
        .py(6.0)
        .hover_fill(t.bg_layer_1)
        .role("button")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            s.ui.toggle(tk.clone());
        })
        .child(chevron)
        .child(
            text(">")
                .font(text_xs_mono(weight::SEMIBOLD))
                .color(t.fg_accent)
                .shrink_by(0.0),
        )
        .child(
            text(first_line.to_owned())
                .font(text_px(11.5, 15.0, weight::NORMAL).family(t.font_mono))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(spacer());

    if is_error {
        header = header.child(
            text("failed")
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(t.danger)
                .shrink_by(0.0),
        );
    }

    if let Some(end) = ended_ms {
        if *end >= *started_ms && *started_ms > 0 {
            header = header.child(
                text(format_duration_ms(end - started_ms))
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            );
        }
    }

    if running {
        header = header.child(
            Spinner::new()
                .size(12.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k)
                .shrink_by(0.0),
        );
    }

    let mut card = col()
        .key(cell_key.clone())
        .w_full()
        .min_w(0.0)
        .fill(t.background)
        .border(1.0, if is_error { t.danger_border } else { t.border_subtle })
        .radius(t.radius_md)
        .clip_rounded(t.radius_md)
        .child(header);

    if open {
        let mut body = col()
            .key(format!("{cell_key}:body"))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .padding(8.0)
            .fill(t.bg_layer_1)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

        if !code.is_empty() {
            body = body.child(view_source_block(
                s,
                cx,
                &format!("{cell_key}:src"),
                &code,
                &lang,
            ));
        }
        if !raw_output.is_empty() {
            body = body.child(
                col()
                    .key(format!("{cell_key}:out"))
                    .w_full()
                    .min_w(0.0)
                    .max_h(220.0)
                    .scroll(ScrollSpec::default())
                    .padding(8.0)
                    .fill(t.background)
                    .border(1.0, if is_error { t.danger_border } else { t.border_subtle })
                    .radius(t.radius_sm)
                    .child(
                        text(raw_output)
                            .font(text_xs_mono(weight::NORMAL))
                            .color(if is_error { t.danger } else { t.fg_secondary })
                            .w_full()
                            .wrap_anywhere()
                            .selectable(true),
                    ),
            );
        }
        card = card.child(body);
    }

    card
}

// ---------------------------------------------------------------------------
// Shared RunToggle & RunHint (reused by `activity_group_card.rs`)
// ---------------------------------------------------------------------------

/// Collapsible header bar for `ToolRunCard` and `ActivityGroupCard`.
/// Never hides affordances: chevron, optional wrench, summary text, env chips, error pill,
/// duration, and running spinner all remain visible within `pane_width`.
pub(crate) fn view_run_toggle(
    _s: &State,
    cx: &mut Cx<State>,
    session_id: &str,
    expand_key: &str,
    key_prefix: &str,
    open: bool,
    summary: &RunSummary,
) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let chevron = icons::chevron_right(12.0, t.fg_tertiary)
        .rotate(if open {
            std::f32::consts::FRAC_PI_2
        } else {
            0.0
        })
        .shrink_by(0.0);

    let sid = session_id.to_owned();
    let ek = expand_key.to_owned();

    let mut r = row()
        .key(format!("{key_prefix}:toggle"))
        .items_center()
        .gap(6.0)
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(5.0)
        .radius(t.radius_md)
        .hover_fill(t.bg_layer_1)
        .role("button")
        .focusable(true)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State, _tx: &mut Tx| {
            toggle_slice_key(s, &sid, &ek);
        })
        .child(chevron);

    if open {
        r = r.child(icons::wrench(12.0, t.fg_tertiary).shrink_by(0.0));
    }

    r = r.child(
        text(summary.label.clone())
            .font(text_xs(weight::MEDIUM))
            .color(if summary.running {
                t.fg_primary
            } else {
                t.fg_secondary
            })
            .truncate(),
    );

    if !open && !summary.envs.is_empty() {
        r = r.child(render_env_chips(&t, &summary.envs, &format!("{key_prefix}:env")));
    }

    r = r.child(spacer());

    if summary.failed > 0 {
        r = r.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .shrink_by(0.0)
                .child(
                    text(if summary.failed == 1 {
                        "1 failed".to_owned()
                    } else {
                        format!("{} failed", summary.failed)
                    })
                    .font(text_px(10.0, 13.0, weight::MEDIUM))
                    .color(t.danger),
                ),
        );
    }

    if let Some(dur) = summary.duration_ms {
        if dur > 0 && !summary.running {
            r = r.child(
                text(format_duration_ms(dur))
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            );
        }
    }

    if summary.running {
        r = r.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k)
                .shrink_by(0.0),
        );
    }

    r
}

/// Muted single-line hint beneath a collapsed `RunToggle` (`✓` / `✗` / `•`).
pub(crate) fn view_run_hint(t: &Tok, hint: &RunHintData, key: &str) -> El {
    let (glyph, gcol, tcol) = match hint.kind {
        HintKind::Ok => ("\u{2713}", t.success, t.fg_tertiary),
        HintKind::Error => ("\u{2717}", t.danger, t.danger),
        HintKind::Live => ("\u{2022}", t.fg_accent, t.fg_secondary),
    };

    row()
        .key(key.to_owned())
        .items_center()
        .gap(5.0)
        .w_full()
        .min_w(0.0)
        .pl(24.0)
        .pr(8.0)
        .child(
            text(glyph)
                .font(text_px(11.0, 14.0, weight::MEDIUM))
                .color(gcol)
                .shrink_by(0.0),
        )
        .child(
            text(hint.text.clone())
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(tcol)
                .truncate(),
        )
}

// ---------------------------------------------------------------------------
// Classification & smart verb summarization (`ToolRunCard.tsx`)
// ---------------------------------------------------------------------------

pub(crate) fn is_python_call(entry: &Entry) -> bool {
    matches!(
        &entry.kind,
        EntryKind::Tool { name, .. }
            if matches!(
                short_tool_name(name),
                "theuth_python" | "python" | "run_python" | "eval_python"
            )
    )
}

pub(crate) fn is_python_group(entries: &[&Entry]) -> bool {
    entries.iter().any(|e| is_python_call(e))
}

pub(crate) fn is_deliverable(entry: &Entry) -> bool {
    let EntryKind::Tool { name, meta, .. } = &entry.kind else {
        return false;
    };
    if meta.get("mcpApp").is_some() || meta.get("mcp_app").is_some() {
        return true;
    }
    matches!(
        name.as_str(),
        "show"
            | "app"
            | "show_file"
            | "show_diff"
            | "show_view"
            | "show_deck"
            | "show_web"
            | "show_pty"
            | "show_window"
            | "show_desktop"
            | "show_note"
            | "show_whiteboard"
            | "wb_create"
            | "desktop_handoff"
            | "share_publish"
            | "task_draft"
            | "agent_draft"
            | "routine_draft"
            | "autoresearch_draft"
            | "env_draft"
            | "profile_draft"
    )
}

pub(crate) fn is_job_entry(entry: &Entry) -> bool {
    matches!(
        &entry.kind,
        EntryKind::Tool { name, meta, .. }
            if name == "start_job" || name == "run_job" || meta.get("job").is_some_and(|v| v.is_object())
    )
}

#[derive(Default)]
struct VerbCounts {
    reads: usize,
    edits: usize,
    writes: usize,
    searches: usize,
    commands: usize,
    web: usize,
    lists: usize,
    other: usize,
}

impl VerbCounts {
    fn tally(&mut self, name: &str) {
        let short = short_tool_name(name).to_ascii_lowercase();
        match short.as_str() {
            "read_file" | "view_file" | "read" | "cat" | "file_read" | "doc_read"
            | "article_read" | "artifact_read" | "archive_read" | "session_read"
            | "terminal_read" | "browser_read" | "knowledge_get" | "meeting_read"
            | "mail_read" => self.reads += 1,
            "edit" | "edit_file" | "replace_in_file" | "str_replace" | "file_edit"
            | "apply_patch" | "patch" | "doc_replace" | "doc_insert" => self.edits += 1,
            "write" | "write_file" | "create_file" | "doc_create" | "knowledge_put" => {
                self.writes += 1
            }
            "grep" | "rg" | "search" | "code_find" | "code_refs" | "find" | "glob"
            | "search_code" | "knowledge_search" | "mail_search" | "meeting_search"
            | "nb_search" => self.searches += 1,
            "bash" | "shell" | "exec" | "run_command" | "node_shell" | "terminal"
            | "start_job" | "run_job" => self.commands += 1,
            "search_web" | "scrape_url" | "crawl" | "map_site" | "read_url" | "http_request"
            | "browser_open" | "browser_click" | "browser_fill" | "browser_run" => self.web += 1,
            "ls" | "list_dir" | "code_map" | "code_outline" | "code_overview" | "doc_list"
            | "knowledge_list" | "task_list" | "mail_list" => self.lists += 1,
            _ => self.other += 1,
        }
    }

    fn format_parts(&self, running: bool) -> Vec<String> {
        let mut parts = Vec::new();
        if self.reads > 0 {
            parts.push(if running {
                format!("Reading {}", plural(self.reads, "file", "files"))
            } else {
                format!("Read {}", plural(self.reads, "file", "files"))
            });
        }
        if self.edits > 0 {
            parts.push(if running {
                format!("Editing {}", plural(self.edits, "file", "files"))
            } else {
                format!("Edited {}", plural(self.edits, "file", "files"))
            });
        }
        if self.writes > 0 {
            parts.push(if running {
                format!("Writing {}", plural(self.writes, "file", "files"))
            } else {
                format!("Wrote {}", plural(self.writes, "file", "files"))
            });
        }
        if self.searches > 0 {
            parts.push(plural(self.searches, "1 search", "searches"));
        }
        if self.commands > 0 {
            parts.push(if running {
                format!("Running {}", plural(self.commands, "command", "commands"))
            } else {
                format!("Ran {}", plural(self.commands, "command", "commands"))
            });
        }
        if self.web > 0 {
            parts.push(plural(self.web, "1 web call", "web calls"));
        }
        if self.lists > 0 {
            parts.push(plural(self.lists, "1 lookup", "lookups"));
        }
        if self.other > 0 {
            if parts.is_empty() {
                parts.push(if running {
                    format!("Running {}", plural(self.other, "tool", "tools"))
                } else {
                    format!("Used {}", plural(self.other, "tool", "tools"))
                });
            } else {
                parts.push(format!("+{} more", self.other));
            }
        }
        parts
    }
}

pub(crate) fn summarize_run(entries: &[&Entry]) -> RunSummary {
    let mut counts = VerbCounts::default();
    let mut running = false;
    let mut failed = 0usize;
    let mut envs_seen = BTreeSet::new();
    let mut envs = Vec::new();
    let mut min_start: Option<u64> = None;
    let mut max_end: Option<u64> = None;

    for e in entries {
        if let EntryKind::Tool {
            name,
            input,
            status,
            started_ms,
            ended_ms,
            meta,
            ..
        } = &e.kind
        {
            counts.tally(name);
            if *status == ToolStatus::Running {
                running = true;
            }
            if *status == ToolStatus::Error {
                failed += 1;
            }
            if *started_ms > 0 {
                min_start = Some(min_start.map_or(*started_ms, |m| m.min(*started_ms)));
            }
            if let Some(end) = *ended_ms {
                max_end = Some(max_end.map_or(end, |m| m.max(end)));
            }
            for env in extract_tool_call_envs(input, meta) {
                if envs_seen.insert(env.clone()) {
                    envs.push(env);
                }
            }
        }
    }

    let parts = counts.format_parts(running);
    let label = if parts.is_empty() {
        format!("{} tools", entries.len())
    } else {
        parts.join(" \u{00b7} ")
    };

    let duration_ms = match (min_start, max_end) {
        (Some(s), Some(e)) if e >= s => Some(e - s),
        _ => None,
    };

    let hint = extract_run_hint(entries, running);

    RunSummary {
        label,
        running,
        failed,
        envs,
        hint,
        duration_ms,
    }
}

pub(crate) fn summarize_python_group(entries: &[&Entry]) -> RunSummary {
    let mut py_cells = 0usize;
    let mut other_tools = 0usize;
    let mut running = false;
    let mut failed = 0usize;
    let mut envs_seen = BTreeSet::new();
    let mut envs = Vec::new();
    let mut min_start: Option<u64> = None;
    let mut max_end: Option<u64> = None;

    for e in entries {
        match &e.kind {
            EntryKind::Tool {
                input,
                status,
                started_ms,
                ended_ms,
                meta,
                ..
            } => {
                if is_python_call(e) {
                    py_cells += 1;
                } else {
                    other_tools += 1;
                }
                if *status == ToolStatus::Running {
                    running = true;
                }
                if *status == ToolStatus::Error {
                    failed += 1;
                }
                if *started_ms > 0 {
                    min_start = Some(min_start.map_or(*started_ms, |m| m.min(*started_ms)));
                }
                if let Some(end) = *ended_ms {
                    max_end = Some(max_end.map_or(end, |m| m.max(end)));
                }
                for env in extract_tool_call_envs(input, meta) {
                    if envs_seen.insert(env.clone()) {
                        envs.push(env);
                    }
                }
            }
            EntryKind::CellResult { status, .. } => {
                if status == "running" {
                    running = true;
                } else if status == "error" || status == "failed" {
                    failed += 1;
                }
            }
            _ => {}
        }
    }

    let mut parts = Vec::new();
    if py_cells == 1 {
        parts.push(if running {
            "Running code".to_owned()
        } else {
            "Ran code".to_owned()
        });
    } else if py_cells > 1 {
        parts.push(if running {
            format!("Running {py_cells} cells")
        } else {
            format!("Ran {py_cells} cells")
        });
    }
    if other_tools > 0 {
        parts.push(plural(other_tools, "1 tool", "tools"));
    }

    let label = if parts.is_empty() {
        "Ran code".to_owned()
    } else {
        parts.join(" \u{00b7} ")
    };

    let duration_ms = match (min_start, max_end) {
        (Some(s), Some(e)) if e >= s => Some(e - s),
        _ => None,
    };

    let hint = extract_run_hint(entries, running);

    RunSummary {
        label,
        running,
        failed,
        envs,
        hint,
        duration_ms,
    }
}

pub(crate) fn extract_run_hint(entries: &[&Entry], running: bool) -> Option<RunHintData> {
    if running {
        // Show the currently running tool's name / progress
        for e in entries.iter().rev() {
            if let EntryKind::Tool {
                name,
                input,
                status: ToolStatus::Running,
                meta,
                ..
            } = &e.kind
            {
                if let Some(p) = json_str(meta, &["progress", "status_text", "statusText"]) {
                    return Some(RunHintData {
                        kind: HintKind::Live,
                        text: p.to_owned(),
                    });
                }
                if let Some(path) = json_str(input, &["path", "file_path", "query", "command"]) {
                    return Some(RunHintData {
                        kind: HintKind::Live,
                        text: format!("{name}: {path}"),
                    });
                }
                return Some(RunHintData {
                    kind: HintKind::Live,
                    text: format!("Running {name}\u{2026}"),
                });
            }
        }
        return None;
    }

    // Prefer the last failed tool's error line if any failed
    for e in entries.iter().rev() {
        if let EntryKind::Tool {
            name,
            output,
            status: ToolStatus::Error,
            ..
        } = &e.kind
        {
            let line = result_line(output.as_ref(), ToolStatus::Error)
                .unwrap_or_else(|| format!("{name} failed"));
            return Some(RunHintData {
                kind: HintKind::Error,
                text: line,
            });
        }
    }

    // Otherwise show the last completed tool's concise result line
    for e in entries.iter().rev() {
        if let EntryKind::Tool { output, status, .. } = &e.kind {
            if let Some(line) = result_line(output.as_ref(), *status) {
                return Some(RunHintData {
                    kind: HintKind::Ok,
                    text: line,
                });
            }
        }
    }

    None
}

fn plural(n: usize, singular: &str, plural_word: &str) -> String {
    if n == 1 {
        if singular.starts_with("1 ") {
            singular.to_owned()
        } else {
            format!("1 {singular}")
        }
    } else {
        format!("{n} {plural_word}")
    }
}
