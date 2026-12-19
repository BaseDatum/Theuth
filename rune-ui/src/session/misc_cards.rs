//! Miscellaneous transcript cards:
//! - `BoardCard` & `BoardQuoteCard` (+ `lib/board-ask.ts` parser)
//! - `InvokeCard` (+ `lib/invoke-record.ts` parser & multi-call group)
//! - `SkillCard` (with side `Sheet` skill viewer)
//!
//! Lane: `session-peers-harness`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/BoardCard.tsx`
//! - `crates/desktop/ui/src/components/chat/BoardQuoteCard.tsx`
//! - `crates/desktop/ui/src/components/chat/InvokeCard.tsx`
//! - `crates/desktop/ui/src/components/chat/SkillCard.tsx`
//! - `crates/desktop/ui/src/lib/board-ask.ts`
//! - `crates/desktop/ui/src/lib/invoke-record.ts`

#![allow(dead_code)]

use rune::{Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};
use serde_json::Value;

use crate::app::State;
use crate::icons;
use crate::session::message_peer::{
    accent_card, card_shell, chip, first_line, is_expanded, markdown_el, neutral_chip, short_id,
    spinner, toggle_expanded,
};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, radius, text_px, text_xs_mono, tok, weight};
use crate::ui::{
    ButtonSize, ButtonVariant, SheetProps, SheetSide, button, sheet_description, sheet_header,
    sheet_title, sheet_with,
};

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/lib/board-ask.ts`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardAsk {
    pub board_id: String,
    pub board_title: Option<String>,
    pub block: Option<String>,
    pub at: Option<String>,
    pub quote: String,
    pub question: String,
}

/// Format an `at` board coordinate/anchor (e.g. `"120,340"` or `"section:intro"`).
pub fn format_at(at: &str) -> String {
    let trimmed = at.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((x, y)) = trimmed.split_once(',')
        && let (Ok(xv), Ok(yv)) = (x.trim().parse::<f64>(), y.trim().parse::<f64>())
    {
        return format!("({}, {})", xv.round() as i64, yv.round() as i64);
    }
    trimmed.to_string()
}

/// Parse a user message produced by asking about a board quote (`[board ...]` header +
/// optional `> ...` quote lines + user question).
pub fn parse_ask(raw: &str) -> Option<BoardAsk> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("[board") {
        return None;
    }
    let close = trimmed.find(']')?;
    let header = trimmed[1..close].trim();
    let rest = trimmed[close + 1..].trim_start_matches(['\r', '\n']);

    // Parse `[board <id> title="..." block="..." at="..."]` or `[board id=... ...]`
    let mut board_id = String::new();
    let mut board_title = None;
    let mut block = None;
    let mut at = None;

    let after_tag = header.strip_prefix("board")?.trim();
    let mut i = 0;
    let bytes = after_tag.as_bytes();
    let mut tokens: Vec<(Option<String>, String)> = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            let key = after_tag[start..i].to_string();
            i += 1;
            let val = if i < bytes.len() && bytes[i] == b'"' {
                i += 1;
                let vs = i;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += 1;
                }
                let s = after_tag[vs..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
                s
            } else {
                let vs = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                after_tag[vs..i].to_string()
            };
            tokens.push((Some(key), val));
        } else {
            tokens.push((None, after_tag[start..i].to_string()));
        }
    }

    for (k, v) in tokens {
        match k.as_deref() {
            None | Some("id") | Some("board") if board_id.is_empty() => board_id = v,
            Some("title") | Some("name") => board_title = Some(v),
            Some("block") | Some("section") => block = Some(v),
            Some("at") | Some("pos") => at = Some(v),
            _ => {}
        }
    }

    let mut quote_lines = Vec::new();
    let mut question_lines = Vec::new();
    let mut in_quote = true;
    for line in rest.lines() {
        if in_quote && let Some(q) = line.strip_prefix('>') {
            quote_lines.push(q.trim_start().to_string());
        } else if in_quote && line.trim().is_empty() && !quote_lines.is_empty() {
            in_quote = false;
        } else {
            in_quote = false;
            question_lines.push(line.to_string());
        }
    }

    Some(BoardAsk {
        board_id,
        board_title,
        block,
        at,
        quote: quote_lines.join("\n").trim().to_string(),
        question: question_lines.join("\n").trim().to_string(),
    })
}

// ---------------------------------------------------------------------------
// Port of `BoardCard.tsx` and `BoardQuoteCard.tsx`
// ---------------------------------------------------------------------------

pub fn is_board_create(name: &str, input: &Value) -> bool {
    if name == "board_create" {
        return true;
    }
    name == "doc_create"
        && input
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|k| k.eq_ignore_ascii_case("board"))
}

pub fn created_board(output: Option<&Value>, input: &Value) -> (Option<String>, String) {
    let out_id = output
        .and_then(|v| {
            v.get("id")
                .or_else(|| v.get("doc_id"))
                .or_else(|| v.get("board_id"))
                .and_then(Value::as_str)
        })
        .map(String::from);
    let out_title = output.and_then(|v| v.get("title").and_then(Value::as_str));
    let in_title = input
        .get("title")
        .or_else(|| input.get("name"))
        .and_then(Value::as_str);
    let title = out_title
        .or(in_title)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("Untitled board")
        .to_string();
    (out_id, title)
}

pub fn drawing_section(input: &Value, meta: &Value) -> Option<String> {
    meta.get("section")
        .or_else(|| meta.get("drawing_section"))
        .or_else(|| input.get("section"))
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .map(String::from)
}

/// Render `BoardQuoteCard` for a parsed `[board ...]` user prompt.
pub fn view_board_quote(
    cx: &Cx<State>,
    key_prefix: &str,
    ask: &BoardAsk,
) -> El {
    let t = tok(cx);
    let accent = t.project_faience;

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .child(icons::message_square_quote(14.0, accent))
        .child(chip(
            ask.board_title
                .as_deref()
                .filter(|v| !v.is_empty())
                .map(String::from)
                .unwrap_or_else(|| {
                    if ask.board_id.is_empty() {
                        "Board".to_string()
                    } else {
                        short_id(&ask.board_id)
                    }
                }),
            accent,
            accent.alpha(0.14),
            Some(accent.alpha(0.32)),
        ));

    if let Some(blk) = ask.block.as_deref().filter(|v| !v.is_empty()) {
        hdr = hdr.child(neutral_chip(t, blk));
    }

    if let Some(at) = ask.at.as_deref().filter(|v| !v.is_empty()) {
        let formatted = format_at(at);
        if !formatted.is_empty() {
            hdr = hdr.child(neutral_chip(t, formatted));
        }
    }

    let mut card = col()
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(9.0)
        .gap(7.0)
        .child(hdr);

    if !ask.quote.is_empty() {
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(6.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .border_sides([0.0, 0.0, 0.0, 2.0], accent.alpha(0.6))
                .child(
                    text(ask.quote.clone())
                        .font(text_xs_mono(weight::NORMAL))
                        .color(t.fg_secondary)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    if !ask.question.is_empty() {
        card = card.child(
            text(ask.question.clone())
                .font(text_px(13.0, 19.0, weight::NORMAL))
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        );
    }

    accent_card(t, format!("{key_prefix}/board-quote"), accent, card)
}

/// Frozen skeleton entry point for `BoardCard` (`EntryKind::Tool`) and `BoardQuoteCard` (`EntryKind::User`).
pub fn view_board(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let key_prefix = format!("board-card/{}/{}", ctx.pane_leaf, entry.id);

    if let EntryKind::User { text: body, .. } = &entry.kind {
        if let Some(ask) = parse_ask(body) {
            return view_board_quote(cx, &key_prefix, &ask);
        }
        return el();
    }

    let EntryKind::Tool {
        input,
        output,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return el();
    };

    let t = tok(cx);
    let accent = t.project_faience;
    let running = matches!(status, ToolStatus::Running);
    let errored = matches!(status, ToolStatus::Error);
    let (board_id, title) = created_board(output.as_ref(), input);
    let section = drawing_section(input, meta);
    let sub = if running {
        match section {
            Some(sec) => format!("drawing · {sec}"),
            None => "drawing…".to_string(),
        }
    } else {
        "board".to_string()
    };

    let stripe_col = if errored { t.danger } else { accent };
    let mut card = col().w_full().min_w(0.0).px(12.0).py(9.0).gap(7.0);

    let mut hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(if running {
            spinner(14.0, accent)
        } else {
            icons::layout_panel_top(14.0, if errored { t.danger } else { accent })
        })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    text(title.clone())
                        .font(text_px(12.5, 16.0, weight::SEMIBOLD))
                        .color(t.fg_primary)
                        .single_line()
                        .truncate(),
                )
                .child(
                    text(sub)
                        .font(text_px(11.0, 14.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .single_line(),
                ),
        );

    if let Some(bid) = board_id.clone() {
        let preview_key = format!("board-preview:{bid}");
        let open_preview = s.ui.is_open(&preview_key);
        let pk_toggle = preview_key.clone();
        let bid_pane = bid.clone();
        let host_sid = ctx.session_id.to_owned();
        let board_title = title.clone();
        hdr = hdr
            .child(
                button(
                    cx,
                    if open_preview { "Hide" } else { "Open" },
                    ButtonVariant::Secondary,
                    ButtonSize::Xs,
                )
                .key(format!("{key_prefix}/open"))
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.toggle(pk_toggle.clone());
                    tx.instant();
                }),
            )
            .child(
                button(
                    cx,
                    vec![icons::app_window(12.0, t.fg_secondary)],
                    ButtonVariant::Ghost,
                    ButtonSize::IconXs,
                )
                .key(format!("{key_prefix}/open-win"))
                .help("Open board in pane")
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.session
                        .pending_pane_requests
                        .push(crate::session::PaneOpenRequest {
                            kind: "whiteboard".to_string(),
                            host_session: host_sid.clone(),
                            key: Some(bid_pane.clone()),
                            title: board_title.clone(),
                            props: serde_json::json!({ "id": bid_pane, "board_id": bid_pane }),
                        });
                    tx.instant();
                }),
            );
    }

    card = card.child(hdr);

    if errored {
        let err_msg = output
            .as_ref()
            .and_then(|v| {
                v.as_str()
                    .map(String::from)
                    .or_else(|| v.get("error").and_then(Value::as_str).map(String::from))
            })
            .unwrap_or_else(|| "Failed to create board".to_string());
        card = card.child(
            text(err_msg)
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.danger)
                .w_full()
                .wrap(),
        );
    }

    if let Some(bid) = board_id
        && s.ui.is_open(&format!("board-preview:{bid}"))
    {
        let content = output
            .as_ref()
            .and_then(|v| v.get("markdown").or_else(|| v.get("content")).and_then(Value::as_str))
            .or_else(|| input.get("content").and_then(Value::as_str))
            .unwrap_or("Board created and ready to open in a tile.");
        card = card.child(
            col()
                .w_full()
                .min_w(0.0)
                .px(9.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .child(markdown_el(cx, format!("{key_prefix}/preview-md"), content)),
        );
    }

    accent_card(t, key_prefix, stripe_col, card)
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/lib/invoke-record.ts` + `InvokeCard.tsx`
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct InvokeRow {
    pub call_id: String,
    pub instruction: String,
    pub vars: Vec<(String, String)>,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub duration_ms: Option<u64>,
    pub status: ToolStatus,
    pub error: Option<String>,
    pub output_preview: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InvokeSummary {
    pub count: usize,
    pub running: usize,
    pub failed: usize,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub total_ms: u64,
}

/// Format latency in ms or seconds (`120ms`, `1.4s`).
pub fn latency(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", (ms as f64) / 1_000.0)
    }
}

/// Extract structured `InvokeRow` from an `EntryKind::Tool` entry (`invoke`).
pub fn invoke_row(entry: &Entry) -> Option<InvokeRow> {
    let EntryKind::Tool {
        call_id,
        input,
        output,
        status,
        started_ms,
        ended_ms,
        meta,
        ..
    } = &entry.kind
    else {
        return None;
    };

    let instruction = input
        .get("instruction")
        .or_else(|| input.get("prompt"))
        .or_else(|| input.get("task"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut vars = Vec::new();
    if let Some(obj) = input.get("vars").or_else(|| input.get("variables")).and_then(Value::as_object) {
        for (k, v) in obj {
            let s = match v {
                Value::String(st) => st.clone(),
                other => other.to_string(),
            };
            vars.push((k.clone(), s));
        }
    }

    let model = meta
        .get("model")
        .or_else(|| output.as_ref().and_then(|o| o.get("model")))
        .or_else(|| input.get("model"))
        .and_then(Value::as_str)
        .map(String::from);

    let usage = output
        .as_ref()
        .and_then(|o| o.get("usage"))
        .or_else(|| meta.get("usage"));
    let input_tokens = usage
        .and_then(|u| u.get("input_tokens").or_else(|| u.get("prompt_tokens")).and_then(Value::as_u64))
        .or_else(|| meta.get("input_tokens").and_then(Value::as_u64));
    let output_tokens = usage
        .and_then(|u| u.get("output_tokens").or_else(|| u.get("completion_tokens")).and_then(Value::as_u64))
        .or_else(|| meta.get("output_tokens").and_then(Value::as_u64));
    let cost_usd = usage
        .and_then(|u| u.get("cost_usd").and_then(Value::as_f64))
        .or_else(|| meta.get("cost_usd").and_then(Value::as_f64))
        .or_else(|| output.as_ref().and_then(|o| o.get("cost_usd").and_then(Value::as_f64)));

    let duration_ms = meta
        .get("duration_ms")
        .and_then(Value::as_u64)
        .or_else(|| ended_ms.and_then(|end| end.checked_sub(*started_ms)));

    let error = if matches!(status, ToolStatus::Error) {
        output
            .as_ref()
            .and_then(|o| {
                o.as_str()
                    .map(String::from)
                    .or_else(|| o.get("error").and_then(Value::as_str).map(String::from))
            })
            .or_else(|| Some("Invoke failed".to_string()))
    } else {
        None
    };

    let output_preview = output.as_ref().and_then(|o| {
        if let Some(s) = o.as_str() {
            Some(s.to_string())
        } else if let Some(s) = o.get("text").or_else(|| o.get("result")).and_then(Value::as_str) {
            Some(s.to_string())
        } else {
            serde_json::to_string_pretty(o).ok()
        }
    });

    Some(InvokeRow {
        call_id: call_id.clone(),
        instruction,
        vars,
        model,
        input_tokens,
        output_tokens,
        cost_usd,
        duration_ms,
        status: *status,
        error,
        output_preview,
    })
}

pub fn summarize_invoke(rows: &[InvokeRow]) -> InvokeSummary {
    let mut sum = InvokeSummary {
        count: rows.len(),
        ..Default::default()
    };
    let mut distinct_models = std::collections::BTreeSet::new();
    for r in rows {
        if matches!(r.status, ToolStatus::Running) {
            sum.running += 1;
        }
        if matches!(r.status, ToolStatus::Error) {
            sum.failed += 1;
        }
        if let Some(m) = &r.model {
            distinct_models.insert(m.clone());
        }
        sum.input_tokens += r.input_tokens.unwrap_or(0);
        sum.output_tokens += r.output_tokens.unwrap_or(0);
        sum.cost_usd += r.cost_usd.unwrap_or(0.0);
        sum.total_ms += r.duration_ms.unwrap_or(0);
    }
    if distinct_models.len() == 1 {
        sum.model = distinct_models.into_iter().next();
    } else if distinct_models.len() > 1 {
        sum.model = Some(format!("{} models", distinct_models.len()));
    }
    sum
}

pub fn invoke_parts(sum: &InvokeSummary) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(m) = &sum.model {
        parts.push(m.clone());
    }
    if sum.input_tokens > 0 || sum.output_tokens > 0 {
        parts.push(format!("{}/{} tok", sum.input_tokens, sum.output_tokens));
    }
    if sum.cost_usd > 0.0001 {
        parts.push(format!("${:.4}", sum.cost_usd));
    }
    if sum.total_ms > 0 {
        parts.push(latency(sum.total_ms));
    }
    parts
}

/// Render a single or grouped `InvokeCard` (`InvokeCard.tsx`).
pub fn view_invoke_group(
    s: &State,
    cx: &Cx<State>,
    ctx: &CardCtx<'_>,
    entries: &[&Entry],
) -> El {
    let rows: Vec<InvokeRow> = entries.iter().filter_map(|e| invoke_row(e)).collect();
    if rows.is_empty() {
        return el();
    }

    let t = tok(cx);
    let accent = t.project_slate;
    let first_id = &entries[0].id;
    let key_prefix = format!("invoke-card/{}/{}", ctx.pane_leaf, first_id);
    let exp_key = format!("invoke-open:{first_id}");
    let open = is_expanded(s, ctx.session_id, &exp_key);

    let sum = summarize_invoke(&rows);
    let parts = invoke_parts(&sum);

    let mut card = card_shell(t, key_prefix.clone());
    let sid = ctx.session_id.to_string();
    let ek = exp_key.clone();

    let mut hdr = row()
        .key(format!("{key_prefix}/hdr"))
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(6.0)
        .flex_wrap()
        .px(10.0)
        .py(7.0)
        .hover_fill(t.bg_layer_1)
        .press_fill(t.bg_layer_2)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut State, tx: &mut Tx| {
            toggle_expanded(s, &sid, &ek);
            tx.instant();
        })
        .child(if open {
            icons::chevron_down(12.0, t.fg_tertiary)
        } else {
            icons::chevron_right(12.0, t.fg_tertiary)
        })
        .child(
            text(if sum.count > 1 {
                format!("↳ invoke ×{}", sum.count)
            } else {
                "↳ invoke".to_string()
            })
            .font(text_xs_mono(weight::SEMIBOLD))
            .color(t.fg_primary)
            .single_line(),
        );

    if !parts.is_empty() {
        hdr = hdr.child(
            text(format!("· {}", parts.join(" · ")))
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.fg_secondary)
                .single_line()
                .truncate(),
        );
    }

    if sum.running > 0 {
        hdr = hdr.child(
            row()
                .items_center()
                .gap(4.0)
                .child(spinner(11.0, t.info))
                .child(
                    text(if sum.count > 1 {
                        format!("{} running", sum.running)
                    } else {
                        "running".to_string()
                    })
                    .font(text_px(11.0, 14.0, weight::MEDIUM))
                    .color(t.info)
                    .single_line(),
                ),
        );
    }

    if sum.failed > 0 {
        hdr = hdr.child(chip(
            if sum.count > 1 {
                format!("{} failed", sum.failed)
            } else {
                "failed".to_string()
            },
            t.danger,
            t.danger_bg,
            Some(t.danger_border.alpha(0.4)),
        ));
    }

    // Single-call inline preview when collapsed
    if !open && rows.len() == 1 && !rows[0].instruction.is_empty() {
        hdr = hdr.child(
            text(first_line(&rows[0].instruction))
                .font(text_px(11.5, 15.0, weight::NORMAL))
                .color(t.fg_tertiary)
                .grow(1.0)
                .min_w(0.0)
                .single_line()
                .truncate(),
        );
    }

    card = card.child(hdr);

    if open {
        let mut body = col()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .px(10.0)
            .py(8.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border_subtle);

        for (idx, r) in rows.iter().enumerate() {
            let mut item = col()
                .key(format!("{key_prefix}/call/{idx}"))
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .px(9.0)
                .py(7.0)
                .radius(radius::SM)
                .fill(t.bg_layer_1)
                .border_sides(
                    [0.0, 0.0, 0.0, 2.0],
                    if matches!(r.status, ToolStatus::Error) {
                        t.danger
                    } else if matches!(r.status, ToolStatus::Running) {
                        t.info
                    } else {
                        accent
                    },
                );

            let mut head = row()
                .w_full()
                .min_w(0.0)
                .items_center()
                .gap(6.0)
                .flex_wrap()
                .child(
                    text(if r.instruction.is_empty() {
                        short_id(&r.call_id)
                    } else {
                        first_line(&r.instruction)
                    })
                    .font(text_px(12.0, 16.0, weight::MEDIUM))
                    .color(t.fg_primary)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
                );

            if let Some(m) = &r.model {
                head = head.child(neutral_chip(t, m));
            }
            if let Some(ms) = r.duration_ms {
                head = head.child(neutral_chip(t, latency(ms)));
            }
            item = item.child(head);

            if !r.vars.is_empty() {
                let mut vrow = row().w_full().min_w(0.0).items_center().gap(4.0).flex_wrap();
                for (k, v) in &r.vars {
                    vrow = vrow.child(neutral_chip(t, format!("{k}={}", first_line(v))));
                }
                item = item.child(vrow);
            }

            if let Some(err) = &r.error {
                item = item.child(
                    text(err.clone())
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(t.danger)
                        .w_full()
                        .wrap(),
                );
            } else if let Some(out) = &r.output_preview
                && !out.trim().is_empty()
            {
                item = item.child(
                    col()
                        .key(format!("{key_prefix}/out/{idx}"))
                        .w_full()
                        .min_w(0.0)
                        .max_h(160.0)
                        .padding(6.0)
                        .radius(radius::SM)
                        .fill(t.background)
                        .border(1.0, t.border_subtle)
                        .scroll(ScrollSpec::default())
                        .child(
                            text(out.clone())
                                .font(text_xs_mono(weight::NORMAL))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap(),
                        ),
                );
            }

            body = body.child(item);
        }

        card = card.child(body);
    }

    card
}

/// Frozen skeleton entry point for `InvokeCard`.
pub fn view_invoke(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    view_invoke_group(s, cx, ctx, &[entry])
}

// ---------------------------------------------------------------------------
// Port of `crates/desktop/ui/src/components/chat/SkillCard.tsx`
// ---------------------------------------------------------------------------

fn skill_info(entry: &Entry) -> (String, Option<String>, String, bool) {
    match &entry.kind {
        EntryKind::Tool {
            name: tool_name,
            input,
            output,
            status,
            meta,
            ..
        } => {
            let skill_name = input
                .get("name")
                .or_else(|| input.get("skill"))
                .or_else(|| output.as_ref().and_then(|o| o.get("name")))
                .or_else(|| meta.get("skill"))
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
                .unwrap_or(tool_name.as_str())
                .to_string();
            let desc = input
                .get("description")
                .or_else(|| output.as_ref().and_then(|o| o.get("description")))
                .and_then(Value::as_str)
                .map(String::from);
            let body = output
                .as_ref()
                .and_then(|o| {
                    o.as_str()
                        .map(String::from)
                        .or_else(|| {
                            o.get("body")
                                .or_else(|| o.get("content"))
                                .or_else(|| o.get("markdown"))
                                .and_then(Value::as_str)
                                .map(String::from)
                        })
                })
                .or_else(|| {
                    input
                        .get("body")
                        .or_else(|| input.get("content"))
                        .and_then(Value::as_str)
                        .map(String::from)
                })
                .unwrap_or_default();
            (skill_name, desc, body, matches!(status, ToolStatus::Running))
        }
        EntryKind::Info { text: t, .. } | EntryKind::User { text: t, .. } => {
            (first_line(t), None, t.clone(), false)
        }
        _ => ("Skill".to_string(), None, String::new(), false),
    }
}

/// Frozen skeleton entry point for `SkillCard` (`SkillCard.tsx`).
pub fn view_skill(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let accent = t.project_plum;
    let key_prefix = format!("skill-card/{}/{}", ctx.pane_leaf, entry.id);
    let sheet_key = format!("skill-sheet:{}:{}", ctx.session_id, entry.id);
    let sheet_open = s.ui.is_open(&sheet_key);

    let (skill_name, desc, body, running) = skill_info(entry);

    let sk_open = sheet_key.clone();
    let mut card = col().w_full().min_w(0.0).px(12.0).py(9.0).gap(6.0);

    let hdr = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .child(if running {
            spinner(14.0, accent)
        } else {
            icons::sparkles(14.0, accent)
        })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(1.0)
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .flex_wrap()
                        .child(
                            text("Skill")
                                .font(text_px(12.0, 16.0, weight::MEDIUM))
                                .color(t.fg_secondary)
                                .single_line(),
                        )
                        .child(chip(
                            skill_name.clone(),
                            accent,
                            accent.alpha(0.14),
                            Some(accent.alpha(0.32)),
                        ))
                        .child(
                            text(if running { "loading…" } else { "added" })
                                .font(text_px(12.0, 16.0, weight::NORMAL))
                                .color(t.fg_secondary)
                                .single_line(),
                        ),
                )
                .child(if let Some(d) = desc.as_deref().filter(|v| !v.trim().is_empty()) {
                    text(d.to_string())
                        .font(text_px(11.5, 15.0, weight::NORMAL))
                        .color(t.fg_tertiary)
                        .w_full()
                        .wrap()
                } else {
                    el()
                }),
        )
        .child(spacer())
        .child(
            button(
                cx,
                vec![
                    icons::book_open(12.0, t.fg_primary),
                    text("Open skill")
                        .font(text_px(11.5, 15.0, weight::MEDIUM))
                        .color(t.fg_primary),
                ],
                ButtonVariant::Secondary,
                ButtonSize::Xs,
            )
            .key(format!("{key_prefix}/open-skill"))
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.toggle(sk_open.clone());
                tx.instant();
            }),
        );

    card = card.child(hdr);

    // Side `Sheet` displaying full skill instructions when opened
    if sheet_open {
        let sk_close = sheet_key.clone();
        let sheet_content = col()
            .w_full()
            .h_full()
            .min_w(0.0)
            .gap(12.0)
            .child(sheet_header(vec![
                sheet_title(cx, None, format!("Skill · {skill_name}")),
                sheet_description(
                    cx,
                    None,
                    desc.unwrap_or_else(|| "Loaded skill instructions".to_string()),
                ),
            ]))
            .child(
                col()
                    .key(format!("{key_prefix}/sheet-scroll"))
                    .w_full()
                    .grow(1.0)
                    .min_w(0.0)
                    .px(16.0)
                    .pb(16.0)
                    .scroll(ScrollSpec::default())
                    .child(if body.trim().is_empty() {
                        text("No skill body content was returned.")
                            .font(text_px(12.5, 18.0, weight::NORMAL))
                            .color(t.fg_tertiary)
                            .w_full()
                            .wrap()
                    } else {
                        markdown_el(cx, format!("{key_prefix}/sheet-md"), &body)
                    }),
            );

        let overlay = sheet_with(
            cx,
            sheet_key.clone(),
            true,
            sheet_content,
            SheetProps::default()
                .side(SheetSide::Right)
                .width(460.0)
                .a11y_label(format!("Skill {skill_name}"))
                .on_close(move |s: &mut State, tx: &mut Tx| {
                    s.ui.close(&sk_close);
                    tx.instant();
                }),
        );
        card = card.child(overlay);
    }

    accent_card(t, key_prefix, accent, card)
}
