//! `MessageTool` dispatcher across all specialized tool families, `PlainTool` (collapsed/expanded),
//! `ReminderCard`, `Source`, and `lib/describe.ts` formatting helpers.
//!
//! Lane: `session-tools-core`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/MessageTool.tsx`
//! - `crates/desktop/ui/src/components/chat/tool-card.ts`
//! - `crates/desktop/ui/src/lib/describe.ts`

use std::collections::BTreeSet;

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use rune_kit::Spinner;
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::code_cards::{
    diff_stats_view, highlight_code_block, json_str, output_as_text, tool_diff,
    view_inline_edit_diff,
};
use crate::session::job_card::{format_duration_ms, is_show_time_card, toggle_slice_key};
use crate::session::{
    CardCtx, Entry, EntryKind, PromptRef, ToolStatus, artifact_card, ask_card, code_cards,
    env_profile_cards, job_card, mcp_app_card, media_compare, media_image, media_player, message,
    misc_cards, peers, secret_cards, send_card, share_publish_card, todo_card, view_cards,
    web_archive_card,
};
use crate::theme::{self, Tok, text_px, text_xs, text_xs_mono, weight};
use crate::theme_kit;
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};

/// Frozen entry point: dispatches every `EntryKind::Tool` to its specialized card renderer or
/// `PlainTool`, and attaches any inline `prompts` (approvals, asks, secret requests) beneath it.
pub fn view(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    prompts: &[PromptRef],
) -> El {
    let EntryKind::Tool {
        name,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("msg-tool-non-tool:{}", entry.id));
    };

    let card = dispatch_tool_card(s, cx, ctx, entry, name, *status, meta);
    attach_prompts(s, cx, ctx, card, prompts, &format!("tool-prompts:{}", entry.id))
}

fn dispatch_tool_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    name: &str,
    status: ToolStatus,
    meta: &Value,
) -> El {
    // 1. Answered `ask_user`
    if name == "ask_user" && status == ToolStatus::Done {
        return ask_card::view_answered(s, cx, ctx, entry);
    }

    // 2. Peer roster card (`meta.roster` non-empty array)
    if meta
        .get("roster")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return peers::view_roster_card(s, cx, ctx, entry);
    }

    // 3. MCP App output (`meta.mcpApp` or `meta.mcp_app`)
    if let Some(mcp_app) = meta.get("mcpApp").or_else(|| meta.get("mcp_app")) {
        if !mcp_app.is_null() {
            if let Some(reason) = json_str(mcp_app, &["unavailable", "unavailableReason"]) {
                return view_plain_tool(
                    s,
                    cx,
                    ctx,
                    entry,
                    Some(format!("App view unavailable \u{00b7} {reason}")),
                );
            }
            return mcp_app_card::view(s, cx, ctx, entry);
        }
    }

    // 4. Media cards tagged in `meta.media_kind` / `meta.mediaKind`
    if let Some(media_kind) = json_str(meta, &["media_kind", "mediaKind"]) {
        match media_kind {
            "image" | "gallery" | "image_gallery" => return media_image::view(s, cx, ctx, entry),
            "compare" => return media_compare::view(s, cx, ctx, entry),
            "audio" | "video" => return media_player::view(s, cx, ctx, entry),
            _ => {}
        }
    }

    // 5. Specialized tool families by tool name
    match name {
        // Artifacts & drafts
        "show"
        | "app"
        | "task_draft"
        | "agent_draft"
        | "routine_draft"
        | "autoresearch_draft"
        | "graph_draft" => artifact_card::view(s, cx, ctx, entry),

        // Web archive
        "archive_page" => web_archive_card::view(s, cx, ctx, entry),

        // Live view / desktop / surface show cards
        "show_web"
        | "show_pty"
        | "show_window"
        | "show_desktop"
        | "show_note"
        | "show_whiteboard"
        | "wb_create"
        | "desktop_handoff" => view_cards::view_show_card(s, cx, ctx, entry),

        // View & deck opened cards
        "show_view" | "show_deck" => job_card::view_opened(s, cx, ctx, entry),

        // Show time receipt
        "show_time" if is_show_time_card(entry) => job_card::view_show_time(s, cx, ctx, entry),

        // File & diff view cards
        "show_file" => code_cards::view_file_card(s, cx, ctx, entry),
        "show_diff" => code_cards::view_diff_card(s, cx, ctx, entry),

        // Web scrape / search / crawl / map
        "crawl" | "map_site" | "scrape_url" | "search_web" => job_card::view_scrape(s, cx, ctx, entry),

        // Share publish
        "share_publish" => share_publish_card::view(s, cx, ctx, entry),

        // Secret show
        "secret_show" => secret_cards::view_show(s, cx, ctx, entry),

        // Environment & profile cards
        "env_draft"
        | "profile_draft"
        | "env_request"
        | "env_login"
        | "env_request_access" => env_profile_cards::view(s, cx, ctx, entry),

        // Reminder card (owned here)
        "remind_me_in" => view_reminder_card(s, cx, ctx, entry),

        // Todo checklist card
        "todo_write" | "todos" | "update_todo" | "todo" => todo_card::view(s, cx, ctx, entry),

        // Peer messaging
        "send_message" | "peer_message" => send_card::view(s, cx, ctx, entry),

        // Invoke / skill / board
        "invoke" => misc_cards::view_invoke(s, cx, ctx, entry),
        "load_skill" => misc_cards::view_skill(s, cx, ctx, entry),
        "board_create" => misc_cards::view_board(s, cx, ctx, entry),
        "item_create" if meta.get("board").is_some() => misc_cards::view_board(s, cx, ctx, entry),

        // Screen pointer context
        "screen_context" => job_card::view_screen_context(s, cx, ctx, entry),

        // Dedicated job card
        "start_job" | "run_job" => job_card::view_job(s, cx, ctx, entry),

        // Image edit / generation when media metadata is present
        "image_edit" | "generate_image"
            if meta.get("image").is_some() || meta.get("media").is_some() =>
        {
            media_image::view(s, cx, ctx, entry)
        }

        // Everything else -> PlainTool
        _ => view_plain_tool(s, cx, ctx, entry, None),
    }
}

// ---------------------------------------------------------------------------
// PlainTool (`MessageTool.tsx`)
// ---------------------------------------------------------------------------

fn view_plain_tool(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    entry: &Entry,
    footer_note: Option<String>,
) -> El {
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
        meta,
    } = &entry.kind
    else {
        return el().key(format!("plain-tool-empty:{}", entry.id));
    };

    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let is_interrupted = *status == ToolStatus::Interrupted;
    let is_child = json_str(meta, &["parentCallId", "parent_call_id"]).is_some();

    let envs = extract_tool_call_envs(input, meta);
    let edit_diff = tool_diff(name, input);
    let code_block = code_details(name, input);
    let desc_lines = if edit_diff.is_some() {
        Vec::new()
    } else {
        describe_lines(name, input)
    };
    let raw_output = output_as_text(output.as_ref());
    let first_res = result_line(output.as_ref(), *status);
    let progress = json_str(meta, &["progress", "status_text", "statusText"]);
    let sandbox_note = json_str(meta, &["sandbox", "sandboxNote", "sandbox_note"]);
    let job_meta = meta.get("job").filter(|v| v.is_object());

    let has_input = !is_empty_json(input);
    let has_output = !raw_output.is_empty();
    let expandable =
        has_input || has_output || edit_diff.is_some() || code_block.is_some() || job_meta.is_some();

    let expand_key = format!("tool:{call_id}");
    let expanded = s
        .session
        .slices
        .get(ctx.session_id)
        .is_some_and(|sl| sl.expanded_keys.contains(&expand_key));
    let card_key = format!("plain-tool:{}:{}", ctx.session_id, entry.id);

    // Header row: NEVER hide affordances (chevron, icon, name, env chips, diff stats, status pill, duration, spinner)
    let chevron = if expandable {
        icons::chevron_right(12.0, t.fg_tertiary)
            .rotate(if expanded {
                std::f32::consts::FRAC_PI_2
            } else {
                0.0
            })
            .shrink_by(0.0)
    } else {
        el().w(12.0).shrink_by(0.0)
    };

    let lead_glyph = if is_child {
        text("\u{21b3}")
            .font(text_xs_mono(weight::NORMAL))
            .color(t.fg_tertiary)
            .shrink_by(0.0)
    } else {
        icons::wrench(13.0, t.fg_tertiary).shrink_by(0.0)
    };

    let mut top_row = row()
        .items_center()
        .gap(6.0)
        .w_full()
        .min_w(0.0)
        .child(chevron)
        .child(lead_glyph)
        .child(
            text(name.clone())
                .font(text_xs_mono(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        );

    if !envs.is_empty() {
        top_row = top_row.child(render_env_chips(&t, &envs, &format!("{card_key}:env")));
    }

    if let Some(diff) = &edit_diff {
        top_row = top_row
            .child(
                text(diff.path.clone())
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                    .color(t.fg_secondary)
                    .truncate(),
            )
            .child(diff_stats_view(cx, diff.added, diff.removed));
    }

    top_row = top_row.child(spacer());

    if is_error {
        top_row = top_row.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.danger_bg)
                .border(1.0, t.danger_border)
                .shrink_by(0.0)
                .child(
                    text("Error")
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.danger),
                ),
        );
    } else if is_interrupted {
        top_row = top_row.child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.warning_bg)
                .border(1.0, t.warning_border)
                .shrink_by(0.0)
                .child(
                    text("Interrupted")
                        .font(text_px(10.0, 13.0, weight::MEDIUM))
                        .color(t.warning),
                ),
        );
    }

    if let Some(end) = ended_ms {
        if *end >= *started_ms && *started_ms > 0 {
            top_row = top_row.child(
                text(format_duration_ms(end - started_ms))
                    .font(text_px(11.0, 14.0, weight::NORMAL).family(t.font_mono))
                    .color(t.fg_tertiary)
                    .shrink_by(0.0),
            );
        }
    }

    if running {
        top_row = top_row.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k)
                .shrink_by(0.0),
        );
    }

    let mut hdr_col = col()
        .key(format!("{card_key}:hdr"))
        .w_full()
        .min_w(0.0)
        .gap(3.0)
        .px(10.0)
        .py(7.0)
        .child(top_row);

    // Described argument lines (collapsed summary)
    for (di, line) in desc_lines.iter().take(2).enumerate() {
        hdr_col = hdr_col.child(
            row()
                .key(format!("{card_key}:desc:{di}"))
                .w_full()
                .min_w(0.0)
                .pl(18.0)
                .child(
                    text(line.clone())
                        .font(text_px(11.0, 15.0, weight::NORMAL).family(t.font_mono))
                        .color(t.fg_secondary)
                        .truncate(),
                ),
        );
    }

    // Live progress or sandbox note
    if let Some(p) = progress {
        hdr_col = hdr_col.child(
            row()
                .w_full()
                .min_w(0.0)
                .pl(18.0)
                .child(
                    text(p)
                        .font(text_px(11.0, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate(),
                ),
        );
    }
    if let Some(sb) = sandbox_note {
        hdr_col = hdr_col.child(
            row()
                .w_full()
                .min_w(0.0)
                .pl(18.0)
                .child(
                    text(sb)
                        .font(text_px(10.5, 14.0, weight::NORMAL))
                        .color(t.warning)
                        .truncate(),
                ),
        );
    }

    // Collapsed first result line (`✓` or `✗`)
    if !expanded {
        if let Some(res) = first_res {
            let (glyph, gcol, tcol) = if is_error {
                ("\u{2717}", t.danger, t.danger)
            } else if is_interrupted {
                ("\u{25cb}", t.warning, t.fg_secondary)
            } else {
                ("\u{2713}", t.success, t.fg_secondary)
            };
            hdr_col = hdr_col.child(
                row()
                    .items_center()
                    .gap(5.0)
                    .w_full()
                    .min_w(0.0)
                    .pl(18.0)
                    .child(
                        text(glyph)
                            .font(text_px(11.0, 14.0, weight::MEDIUM))
                            .color(gcol)
                            .shrink_by(0.0),
                    )
                    .child(
                        text(res)
                            .font(text_px(11.5, 15.0, weight::NORMAL))
                            .color(tcol)
                            .truncate(),
                    ),
            );
        }
    }

    if expandable {
        let sid = ctx.session_id.to_owned();
        let ek = expand_key.clone();
        hdr_col = hdr_col
            .role("button")
            .focusable(true)
            .press_on_return()
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_1)
            .on_press(move |s: &mut State, _tx: &mut Tx| {
                toggle_slice_key(s, &sid, &ek);
            });
    }

    let border_col = if is_error {
        t.danger_border
    } else {
        t.border_subtle
    };

    let mut card = col()
        .key(card_key.clone())
        .w_full()
        .min_w(0.0)
        .fill(t.background)
        .border(1.0, border_col)
        .radius(t.radius_lg)
        .clip_rounded(t.radius_lg)
        .child(hdr_col);

    // Expanded details
    if expanded && expandable {
        let mut body = col()
            .key(format!("{card_key}:body"))
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .padding(10.0)
            .fill(t.bg_layer_1)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

        // 1. Source code block (python, bash, sql, etc.)
        if let Some((code, lang)) = &code_block {
            body = body.child(view_source_block(
                s,
                cx,
                &format!("{card_key}:src"),
                code,
                lang,
            ));
        }

        // 2. Inline file-edit diff
        if let Some(diff) = &edit_diff {
            body = body.child(view_inline_edit_diff(
                s,
                cx,
                &format!("{card_key}:diff"),
                diff,
            ));
        }

        // 3. Formatted JSON input (when non-empty and not solely redundant with source/diff)
        let show_json_input = has_input
            && (code_block.is_none() || input.as_object().is_some_and(|m| m.len() > 1))
            && edit_diff.is_none();
        if show_json_input {
            let pretty = serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string());
            body = body.child(view_copyable_block(
                s,
                cx,
                &format!("{card_key}:in"),
                "Input",
                &pretty,
                Some("json"),
                false,
                220.0,
            ));
        }

        // 4. Embedded job widget if `meta.job` present, otherwise raw Output/Error block
        if let Some(jm) = job_meta {
            body = body.child(job_card::view_embedded_job(
                s,
                cx,
                ctx,
                &format!("{card_key}:job"),
                call_id,
                input,
                output.as_ref(),
                *status,
                *started_ms,
                *ended_ms,
                jm,
            ));
        } else if has_output {
            body = body.child(view_copyable_block(
                s,
                cx,
                &format!("{card_key}:out"),
                if is_error { "Error" } else { "Output" },
                &raw_output,
                None,
                is_error,
                300.0,
            ));
        }

        card = card.child(body);
    }

    if let Some(note) = footer_note {
        card = card.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(5.0)
                .fill(t.bg_layer_1)
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle)
                .child(
                    text(note)
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .truncate(),
                ),
        );
    }

    card
}

// ---------------------------------------------------------------------------
// ReminderCard (`MessageTool.tsx`)
// ---------------------------------------------------------------------------

fn view_reminder_card(_s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = theme::tok(cx);
    let k = theme_kit::kit(cx);

    let EntryKind::Tool {
        input,
        output,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return el().key(format!("reminder-empty:{}", entry.id));
    };

    let running = *status == ToolStatus::Running;
    let is_error = *status == ToolStatus::Error;
    let raw = output_as_text(output.as_ref());

    let reminder_id = json_str(meta, &["reminder_id", "reminderId", "id"])
        .or_else(|| {
            output
                .as_ref()
                .and_then(|v| json_str(v, &["id", "reminder_id"]))
        })
        .unwrap_or("");
    let message_text = json_str(input, &["message", "prompt", "text", "note"])
        .or_else(|| json_str(meta, &["message"]))
        .unwrap_or("");
    let delay = json_str(input, &["in", "delay", "duration", "after"])
        .map(str::to_owned)
        .or_else(|| {
            input
                .get("seconds")
                .and_then(Value::as_u64)
                .map(|s| format_duration_ms(s * 1000))
        })
        .or_else(|| {
            input
                .get("minutes")
                .and_then(Value::as_u64)
                .map(|m| format!("{m}m"))
        });

    let reminder_state = json_str(meta, &["state", "status"]).unwrap_or(match status {
        ToolStatus::Running => "scheduling",
        ToolStatus::Done => "scheduled",
        ToolStatus::Error => "error",
        ToolStatus::Interrupted => "cancelled",
    });

    let (badge_label, badge_fg, badge_bg) = match reminder_state {
        "fired" | "delivered" => (reminder_state.to_owned(), t.success, t.success_bg),
        "cancelled" | "canceled" => ("cancelled".to_owned(), t.warning, t.warning_bg),
        "error" => ("failed".to_owned(), t.danger, t.danger_bg),
        _ => {
            let lbl = match &delay {
                Some(d) => format!("in {d}"),
                None => reminder_state.to_owned(),
            };
            (lbl, t.fg_accent, t.info_bg)
        }
    };

    let title = if reminder_id.is_empty() {
        "Reminder".to_owned()
    } else {
        format!("Reminder {reminder_id}")
    };

    let mut header = row()
        .items_center()
        .gap(7.0)
        .w_full()
        .min_w(0.0)
        .child(icons::timer(14.0, t.fg_tertiary).shrink_by(0.0))
        .child(
            text(title)
                .font(text_xs(weight::MEDIUM))
                .color(t.fg_primary)
                .truncate(),
        )
        .child(spacer())
        .child(
            el().px(6.0)
                .py(1.0)
                .radius(999.0)
                .fill(badge_bg)
                .shrink_by(0.0)
                .child(
                    text(badge_label)
                        .font(text_px(10.5, 13.0, weight::MEDIUM))
                        .color(badge_fg),
                ),
        );

    if running {
        header = header.child(
            Spinner::new()
                .size(13.0)
                .color(t.fg_secondary)
                .essential(true)
                .build(&k)
                .shrink_by(0.0),
        );
    }

    let mut card = col()
        .key(format!("reminder:{}:{}", ctx.session_id, entry.id))
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .px(12.0)
        .py(9.0)
        .fill(t.background)
        .border(1.0, if is_error { t.danger_border } else { t.border_subtle })
        .radius(t.radius_lg)
        .child(header);

    if !message_text.is_empty() {
        card = card.child(
            text(message_text)
                .font(text_xs(weight::NORMAL))
                .color(t.fg_secondary)
                .w_full()
                .wrap(),
        );
    }

    if is_error && !raw.is_empty() {
        let first = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or(&raw);
        card = card.child(
            text(first.to_owned())
                .font(text_xs(weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    card
}

// ---------------------------------------------------------------------------
// Shared building blocks (`Source`, copyable blocks, env chips, prompts)
// ---------------------------------------------------------------------------

/// Syntax-highlighted `Source` block with language badge and copy button (`MessageTool.tsx`).
pub(crate) fn view_source_block(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    code: &str,
    lang: &str,
) -> El {
    view_copyable_block(s, cx, key, lang, code, Some(lang), false, 280.0)
}

#[allow(clippy::too_many_arguments)]
fn view_copyable_block(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    label: &str,
    content: &str,
    lang: Option<&str>,
    is_error: bool,
    max_h: f32,
) -> El {
    let t = theme::tok(cx);
    let copied_key = format!("copied:{key}");
    let copied = s.ui.is_open(&copied_key);
    let text_for_copy = content.to_owned();
    let ck = copied_key.clone();

    let copy_btn = button_with(
        cx,
        vec![
            if copied {
                icons::check(11.0, t.success)
            } else {
                icons::copy(11.0, t.fg_tertiary)
            },
            text(if copied { "Copied" } else { "Copy" })
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(if copied { t.success } else { t.fg_tertiary }),
        ],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("{key}:copy"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        tx.copy(text_for_copy.clone());
        s.ui.open(ck.clone());
    });

    let bar = row()
        .items_center()
        .justify_between()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(4.0)
        .fill(t.bg_layer_2.alpha(0.6))
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border_subtle)
        .child(
            text(label)
                .font(text_px(10.5, 13.0, weight::MEDIUM))
                .color(if is_error { t.danger } else { t.fg_tertiary }),
        )
        .child(copy_btn);

    let code_style = text_xs_mono(weight::NORMAL);
    let body_el = if let Some(l) = lang {
        highlight_code_block(cx, content, Some(l), None, code_style)
    } else {
        text(content.to_owned())
            .font(code_style)
            .color(if is_error { t.danger } else { t.fg_primary })
            .selectable(true)
    };

    let scroller = if lang.is_some() {
        col()
            .key(format!("{key}:scroll"))
            .w_full()
            .min_w(0.0)
            .max_h(max_h)
            .scroll_xy()
            .padding(8.0)
            .child(body_el)
    } else {
        col()
            .key(format!("{key}:scroll"))
            .w_full()
            .min_w(0.0)
            .max_h(max_h)
            .scroll(ScrollSpec::default())
            .padding(8.0)
            .child(body_el.w_full().wrap_anywhere())
    };

    col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .fill(t.background)
        .border(1.0, if is_error { t.danger_border } else { t.border_subtle })
        .radius(t.radius_md)
        .clip_rounded(t.radius_md)
        .child(bar)
        .child(scroller)
}

/// Extract environment names referenced by a tool call (`input.env` / `input.envs` / `meta.envs`).
pub(crate) fn extract_tool_call_envs(input: &Value, meta: &Value) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut push = |s: &str| {
        let t = s.trim();
        if !t.is_empty() && seen.insert(t.to_owned()) {
            out.push(t.to_owned());
        }
    };

    for container in [meta, input] {
        if let Some(s) = container.get("env").and_then(Value::as_str) {
            push(s);
        }
        for key in ["envs", "environments", "env_names", "envNames"] {
            if let Some(arr) = container.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(s) = item.as_str() {
                        push(s);
                    } else if let Some(s) = json_str(item, &["name", "id"]) {
                        push(s);
                    }
                }
            }
        }
    }
    out
}

/// Renders compact environment chips (`ToolEnvChips`) using semantic theme colors.
pub(crate) fn render_env_chips(t: &Tok, envs: &[String], key_prefix: &str) -> El {
    let mut r = row().items_center().gap(4.0).shrink_by(0.0);
    for (idx, env) in envs.iter().take(3).enumerate() {
        r = r.child(
            el().key(format!("{key_prefix}:{idx}"))
                .px(5.0)
                .py(1.0)
                .radius(999.0)
                .fill(t.project_faience.alpha(0.14))
                .border(1.0, t.project_faience.alpha(0.32))
                .shrink_by(0.0)
                .child(
                    text(env.clone())
                        .font(text_px(10.0, 12.0, weight::MEDIUM))
                        .color(t.project_faience),
                ),
        );
    }
    if envs.len() > 3 {
        r = r.child(
            text(format!("+{}", envs.len() - 3))
                .font(text_px(10.0, 12.0, weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }
    r
}

/// Attach inline prompts (`Approval`, `Ask`, `Secret`, `Unlock`) below any card/group.
pub(crate) fn attach_prompts(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    card: El,
    prompts: &[PromptRef],
    key_prefix: &str,
) -> El {
    if prompts.is_empty() {
        return card;
    }
    let mut wrap = col()
        .key(key_prefix.to_owned())
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(card);
    for prompt in prompts {
        wrap = wrap.child(message::view_prompt(s, cx, ctx, prompt, None));
    }
    wrap
}

// ---------------------------------------------------------------------------
// Port of `lib/describe.ts` (`codeDetails`, `describe`, `resultLine`)
// ---------------------------------------------------------------------------

/// Extracts `(code, lang)` when a tool call carries executable code/script/query.
pub(crate) fn code_details(name: &str, input: &Value) -> Option<(String, String)> {
    let short = short_tool_name(name);
    match short {
        "theuth_python" | "python" | "run_python" | "eval_python" => {
            let code = json_str(input, &["code", "script", "source"])?;
            Some((code.to_owned(), "python".to_owned()))
        }
        "bash" | "shell" | "exec" | "run_command" | "node_shell" | "terminal" => {
            let cmd = json_str(input, &["command", "cmd", "script"])?;
            Some((cmd.to_owned(), "bash".to_owned()))
        }
        "sql" | "query_sql" | "sqlite" => {
            let q = json_str(input, &["sql", "query"])?;
            Some((q.to_owned(), "sql".to_owned()))
        }
        "browser_eval" | "browser_run" => {
            let code = json_str(input, &["code", "script", "expression"])?;
            Some((code.to_owned(), "javascript".to_owned()))
        }
        _ => {
            if let Some(code) = json_str(input, &["code"]) {
                let lang = json_str(input, &["lang", "language"]).unwrap_or("text");
                Some((code.to_owned(), lang.to_owned()))
            } else {
                None
            }
        }
    }
}

/// Concise argument summary lines shown on a collapsed `PlainTool` (`lib/describe.ts` `describe`).
pub(crate) fn describe_lines(name: &str, input: &Value) -> Vec<String> {
    let short = short_tool_name(name);
    if let Some((code, _)) = code_details(name, input) {
        let first = code
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .or_else(|| code.lines().map(str::trim).find(|l| !l.is_empty()));
        return first.map(|l| vec![truncate_chars(l, 120)]).unwrap_or_default();
    }

    if let Some(path) = json_str(input, &["path", "file_path", "file", "target_file"]) {
        let mut line = path.to_owned();
        if let Some(start) = input
            .get("start_line")
            .or_else(|| input.get("line"))
            .and_then(Value::as_u64)
        {
            if let Some(end) = input.get("end_line").and_then(Value::as_u64) {
                line.push_str(&format!(":{start}-{end}"));
            } else {
                line.push_str(&format!(":{start}"));
            }
        }
        return vec![line];
    }

    if let Some(q) = json_str(input, &["query", "pattern", "regex", "search"]) {
        let mut out = vec![truncate_chars(q, 120)];
        if let Some(dir) = json_str(input, &["dir", "directory", "root", "cwd"]) {
            out.push(format!("in {dir}"));
        }
        return out;
    }

    if let Some(url) = json_str(input, &["url", "href", "endpoint"]) {
        return vec![truncate_chars(url, 120)];
    }

    // Generic fallback: show up to 2 compact `key=value` entries
    let Some(obj) = input.as_object() else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for (k, v) in obj {
        if lines.len() >= 2 {
            break;
        }
        let val_str = match v {
            Value::String(s) if !s.is_empty() => truncate_chars(s.lines().next().unwrap_or(s), 80),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Array(a) => format!("[{} items]", a.len()),
            _ => continue,
        };
        if short == "read_file" || short == "glob" {
            lines.push(val_str);
        } else {
            lines.push(format!("{k}: {val_str}"));
        }
    }
    lines
}

/// First concise result line shown below a collapsed tool card (`lib/describe.ts` `resultLine`).
pub(crate) fn result_line(output: Option<&Value>, status: ToolStatus) -> Option<String> {
    if status == ToolStatus::Running {
        return None;
    }
    let raw = output_as_text(output);
    let first = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(truncate_chars(first, 140))
}

pub(crate) fn short_tool_name(name: &str) -> &str {
    let s = name.rsplit(':').next().unwrap_or(name);
    s.rsplit('.').next().unwrap_or(s)
}

fn is_empty_json(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max {
            out.push('\u{2026}');
            break;
        }
        out.push(ch);
    }
    out
}
