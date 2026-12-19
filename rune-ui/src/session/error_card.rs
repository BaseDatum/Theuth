//! Error card classifier and renderer (`ErrorCard.tsx` + `error-card.ts`).
//!
//! Lane: `session-transcript-messages`.
//! React sources:
//! - `crates/desktop/ui/src/components/chat/error-card.ts`
//! - `crates/desktop/ui/src/components/chat/ErrorCard.tsx`

#![allow(dead_code, unused_variables)]

use rune::{Color, Cursor, Cx, El, ScrollSpec, Tx, col, el, row, spacer, text};

use crate::app::State;
use crate::icons;
use crate::session::{CardCtx, Entry, EntryKind, chrome};
use crate::theme::{Tok, radius, text_px, text_sm, text_xs, text_xs_mono, tok, weight};
use crate::ui::{ButtonProps, ButtonSize, ButtonVariant, button_with};
use crate::wire::methods::SendInput;

// ---------------------------------------------------------------------------
// Pure error classification & fact extraction (`error-card.ts`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorKind {
    Auth,
    Rate,
    Quota,
    Context,
    Timeout,
    Network,
    Server,
    Invalid,
    Generic,
}

impl ErrorKind {
    pub(crate) fn badge_label(self) -> &'static str {
        match self {
            Self::Auth => "Auth",
            Self::Rate => "Rate limit",
            Self::Quota => "Quota",
            Self::Context => "Context length",
            Self::Timeout => "Timeout",
            Self::Network => "Network",
            Self::Server => "Provider error",
            Self::Invalid => "Invalid request",
            Self::Generic => "Error",
        }
    }

    pub(crate) fn default_title(self) -> &'static str {
        match self {
            Self::Auth => "Authentication failed",
            Self::Rate => "Rate limited",
            Self::Quota => "Usage quota reached",
            Self::Context => "Context limit exceeded",
            Self::Timeout => "Request timed out",
            Self::Network => "Connection error",
            Self::Server => "Provider unavailable",
            Self::Invalid => "Request rejected",
            Self::Generic => "Turn failed",
        }
    }

    pub(crate) fn hint(self) -> Option<&'static str> {
        match self {
            Self::Auth => Some("Check your provider API key or OAuth login in Settings."),
            Self::Rate => Some("Wait a moment and retry, or switch to another model."),
            Self::Quota => Some("Your account quota or billing limit has been reached."),
            Self::Context => {
                Some("Compact the conversation or remove heavy items from context.")
            }
            Self::Timeout => Some("The provider took too long to respond. Retry the turn."),
            Self::Network => Some("Check your network connection and retry."),
            Self::Server => {
                Some("This looks like a transient upstream outage. Retry or switch models.")
            }
            Self::Invalid => Some("Try switching models or adjusting the last message."),
            Self::Generic => None,
        }
    }

    pub(crate) fn icon(self, size: f32, color: Color) -> El {
        match self {
            Self::Auth => icons::key_round(size, color),
            Self::Rate => icons::gauge(size, color),
            Self::Quota => icons::triangle_alert(size, color),
            Self::Context => icons::file_warning(size, color),
            Self::Timeout => icons::hourglass(size, color),
            Self::Network => icons::wifi_off(size, color),
            Self::Server => icons::server_crash(size, color),
            Self::Invalid => icons::circle_alert(size, color),
            Self::Generic => icons::circle_x(size, color),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedError {
    pub kind: ErrorKind,
    pub title: String,
    pub lines: Vec<String>,
    pub provider: Option<String>,
    pub status_code: Option<u16>,
    pub hint: Option<String>,
    pub raw: String,
    pub message_file: Option<String>,
}

fn classify_error(raw: &str, code: Option<&str>, status: Option<u16>) -> ErrorKind {
    let lower = raw.to_ascii_lowercase();
    let code_lower = code.unwrap_or("").to_ascii_lowercase();

    if status == Some(401)
        || status == Some(403)
        || code_lower.contains("auth")
        || lower.contains("unauthorized")
        || lower.contains("invalid api key")
        || lower.contains("invalid_api_key")
        || lower.contains("authentication_error")
        || lower.contains("permission_error")
        || lower.contains("oauth")
    {
        return ErrorKind::Auth;
    }
    if status == Some(429)
        || code_lower.contains("rate")
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("overloaded")
    {
        return ErrorKind::Rate;
    }
    if lower.contains("quota")
        || lower.contains("insufficient_quota")
        || lower.contains("billing")
        || lower.contains("credit balance")
        || lower.contains("usage limit")
    {
        return ErrorKind::Quota;
    }
    if code_lower.contains("context")
        || lower.contains("context length")
        || lower.contains("context_length")
        || lower.contains("maximum context")
        || lower.contains("prompt is too long")
        || lower.contains("too many tokens")
        || lower.contains("token limit")
    {
        return ErrorKind::Context;
    }
    if status == Some(408)
        || status == Some(504)
        || code_lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("deadline exceeded")
    {
        return ErrorKind::Timeout;
    }
    if lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("dns")
        || lower.contains("network")
        || lower.contains("eof")
        || lower.contains("broken pipe")
        || lower.contains("unreachable")
    {
        return ErrorKind::Network;
    }
    if matches!(status, Some(500..=599))
        || lower.contains("internal server error")
        || lower.contains("bad gateway")
        || lower.contains("service unavailable")
    {
        return ErrorKind::Server;
    }
    if status == Some(400)
        || status == Some(422)
        || lower.contains("invalid_request")
        || lower.contains("bad request")
    {
        return ErrorKind::Invalid;
    }
    ErrorKind::Generic
}

fn detect_status_code(raw: &str, code: Option<&str>) -> Option<u16> {
    if let Some(c) = code
        && let Ok(n) = c.trim().parse::<u16>()
        && (400..=599).contains(&n)
    {
        return Some(n);
    }
    for token in raw.split(|c: char| !c.is_ascii_digit()) {
        if token.len() == 3
            && let Ok(n) = token.parse::<u16>()
            && matches!(
                n,
                400 | 401 | 403 | 404 | 408 | 413 | 422 | 429 | 500 | 502 | 503 | 504 | 529
            )
        {
            return Some(n);
        }
    }
    None
}

fn detect_provider(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    for (needle, label) in [
        ("anthropic", "Anthropic"),
        ("claude", "Anthropic"),
        ("openai", "OpenAI"),
        ("gemini", "Google"),
        ("generativelanguage.googleapis", "Google"),
        ("openrouter", "OpenRouter"),
        ("bedrock", "Bedrock"),
        ("vertex", "Vertex AI"),
        ("ollama", "Ollama"),
        ("groq", "Groq"),
        ("x.ai", "xAI"),
    ] {
        if lower.contains(needle) {
            return Some(label.to_string());
        }
    }
    None
}

fn extract_message_file(raw: &str, explicit: Option<&str>) -> Option<String> {
    if let Some(f) = explicit.filter(|s| !s.trim().is_empty()) {
        return Some(f.trim().to_string());
    }
    let start = raw.find("<message_file")?;
    let after = &raw[start..];
    let gt = after.find('>')?;
    let rest = &after[gt + 1..];
    let end = rest.find("</message_file>").unwrap_or(rest.len());
    let inner = rest[..end].trim();
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_string())
    }
}

pub(crate) fn parse_error(
    raw: &str,
    code: Option<&str>,
    explicit_file: Option<&str>,
) -> ParsedError {
    let status_code = detect_status_code(raw, code);
    let kind = classify_error(raw, code, status_code);
    let provider = detect_provider(raw);
    let message_file = extract_message_file(raw, explicit_file);

    let cleaned = if let Some(s_idx) = raw.find("<message_file") {
        let before = raw[..s_idx].trim();
        let after = raw[s_idx..]
            .find("</message_file>")
            .map(|e| raw[s_idx + e + "</message_file>".len()..].trim())
            .unwrap_or("");
        format!("{before}\n{after}").trim().to_string()
    } else {
        raw.trim().to_string()
    };

    let mut lines: Vec<String> = Vec::new();
    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !lines.iter().any(|l| l == trimmed) {
            lines.push(trimmed.to_string());
        }
    }
    if lines.is_empty() {
        lines.push(kind.default_title().to_string());
    }

    let title = match &provider {
        Some(p) => format!("{p} · {}", kind.default_title()),
        None => kind.default_title().to_string(),
    };

    ParsedError {
        kind,
        title,
        lines,
        provider,
        status_code,
        hint: kind.hint().map(str::to_string),
        raw: raw.to_string(),
        message_file,
    }
}

// ---------------------------------------------------------------------------
// Frozen seam: `view`
// ---------------------------------------------------------------------------

/// Renders an `EntryKind::Error` card (`ErrorCard.tsx`).
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Error {
        message,
        code,
        retryable,
        message_file,
    } = &entry.kind
    else {
        return el().key(format!(
            "session/{}/error-wrong/{}",
            ctx.session_id, entry.id
        ));
    };

    let t = tok(cx);
    let parsed = parse_error(message, code.as_deref(), message_file.as_deref());
    let detail_key = format!("error-raw/{}", entry.id);
    let show_raw = chrome::is_expanded(s, ctx.session_id, &detail_key);
    let is_long_or_multiline = parsed.lines.len() > 2 || parsed.raw.len() > 220;

    let mut header = row()
        .w_full()
        .min_w(0.0)
        .items_center()
        .gap(8.0)
        .flex_wrap()
        .child(parsed.kind.icon(15.0, t.status_danger_fg))
        .child(
            text(parsed.title.clone())
                .font(text_sm(weight::SEMIBOLD))
                .color(t.status_danger_fg)
                .min_w(0.0),
        )
        .child(view_chip(
            &t,
            parsed.kind.badge_label(),
            t.status_danger_border.alpha(0.25),
            t.status_danger_fg,
        ));

    if let Some(status) = parsed.status_code {
        header = header.child(view_mono_chip(
            &t,
            &format!("HTTP {status}"),
            t.bg_layer_2.alpha(0.7),
            t.fg_secondary,
        ));
    }
    if let Some(c) = code.as_deref().filter(|c| !c.trim().is_empty()) {
        header = header.child(view_mono_chip(
            &t,
            c,
            t.bg_layer_2.alpha(0.7),
            t.fg_secondary,
        ));
    }
    header = header.child(spacer());

    let mut body = col().w_full().min_w(0.0).gap(4.0);
    for line in parsed.lines.iter().take(2) {
        body = body.child(
            text(line.clone())
                .font(text_sm(weight::NORMAL))
                .color(t.fg_primary)
                .wrap()
                .wrap_anywhere()
                .selectable(true),
        );
    }
    if parsed.lines.len() > 2 && !show_raw {
        body = body.child(
            text(format!("+{} more lines", parsed.lines.len() - 2))
                .font(text_xs(weight::NORMAL))
                .color(t.fg_tertiary),
        );
    }

    let file_row = parsed.message_file.as_ref().map(|path| {
        let path_copy = path.clone();
        let file_name = path.rsplit('/').next().unwrap_or(path);
        row()
            .key(format!("session/{}/err-file/{}", ctx.session_id, entry.id))
            .role("button")
            .label(format!("Copy message file path {file_name}"))
            .items_center()
            .gap(6.0)
            .px(8.0)
            .py(5.0)
            .radius(radius::SM)
            .fill(t.bg_layer_1.alpha(0.85))
            .hover_fill(t.bg_layer_2)
            .border(1.0, t.border_subtle)
            .cursor(Cursor::Pointer)
            .focusable(true)
            .press_on_return()
            .help(path.clone())
            .child(icons::file_text(13.0, t.fg_secondary))
            .child(
                text(format!("Saved message: {file_name}"))
                    .font(text_xs_mono(weight::MEDIUM))
                    .color(t.fg_primary)
                    .truncate()
                    .min_w(0.0),
            )
            .child(icons::copy(11.0, t.fg_tertiary))
            .on_press(move |_st: &mut State, tx: &mut Tx| {
                tx.copy(path_copy.clone());
            })
    });

    let hint_el = parsed.hint.as_ref().map(|h| {
        text(h.clone())
            .font(text_xs(weight::NORMAL))
            .color(t.fg_secondary)
            .wrap()
    });

    let raw_section = if is_long_or_multiline || show_raw {
        let sid_toggle = ctx.session_id.to_string();
        let k_toggle = detail_key.clone();
        let raw_copy = parsed.raw.clone();

        let mut sec = col().w_full().min_w(0.0).gap(6.0).child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(
                    row()
                        .key(format!(
                            "session/{}/err-raw-btn/{}",
                            ctx.session_id, entry.id
                        ))
                        .role("button")
                        .label(if show_raw {
                            "Hide full error"
                        } else {
                            "Full error"
                        })
                        .items_center()
                        .gap(4.0)
                        .px(4.0)
                        .py(2.0)
                        .radius(radius::SM)
                        .hover_fill(t.bg_layer_2.alpha(0.6))
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .child(if show_raw {
                            icons::chevron_down(12.0, t.fg_tertiary)
                        } else {
                            icons::chevron_right(12.0, t.fg_tertiary)
                        })
                        .child(
                            text(if show_raw {
                                "Hide full error"
                            } else {
                                "Full error"
                            })
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_secondary),
                        )
                        .on_press(move |st: &mut State, _tx: &mut Tx| {
                            chrome::toggle_key(st, &sid_toggle, &k_toggle);
                        }),
                )
                .child(spacer())
                .child(
                    row()
                        .key(format!("session/{}/err-copy/{}", ctx.session_id, entry.id))
                        .role("button")
                        .label("Copy error")
                        .items_center()
                        .gap(4.0)
                        .px(6.0)
                        .py(2.0)
                        .radius(radius::SM)
                        .hover_fill(t.bg_layer_2.alpha(0.7))
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .child(icons::copy(11.0, t.fg_tertiary))
                        .child(
                            text("Copy error")
                                .font(text_xs(weight::MEDIUM))
                                .color(t.fg_secondary),
                        )
                        .on_press(move |_st: &mut State, tx: &mut Tx| {
                            tx.copy(raw_copy.clone());
                        }),
                ),
        );

        if show_raw {
            sec = sec.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .max_h(220.0)
                    .scroll(ScrollSpec::default())
                    .padding(10.0)
                    .radius(radius::SM)
                    .fill(t.bg_layer_1.alpha(0.85))
                    .border(1.0, t.border_subtle)
                    .child(
                        text(parsed.raw.clone())
                            .font(text_xs_mono(weight::NORMAL))
                            .color(t.fg_secondary)
                            .wrap_anywhere()
                            .selectable(true),
                    ),
            );
        }
        Some(sec)
    } else {
        None
    };

    let actions = if !ctx.read_only {
        let sid_retry = ctx.session_id.to_string();
        let last_user_text = last_user_message_text(s, ctx.session_id);
        let mut act = row().w_full().items_center().gap(8.0).pt(2.0);

        if *retryable
            || matches!(
                parsed.kind,
                ErrorKind::Rate | ErrorKind::Timeout | ErrorKind::Network | ErrorKind::Server
            )
            || last_user_text.is_some()
        {
            let retry_prompt = last_user_text.unwrap_or_else(|| "Continue.".to_string());
            act = act.child(
                button_with(
                    cx,
                    vec![
                        icons::refresh_cw(12.0, t.fg_primary),
                        text("Retry")
                            .font(text_xs(weight::MEDIUM))
                            .color(t.fg_primary),
                    ],
                    ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                        .key(format!("session/{}/err-retry/{}", ctx.session_id, entry.id)),
                )
                .on_press(move |st: &mut State, _tx: &mut Tx| {
                    st.rpc.call::<SendInput>(
                        (
                            Some(sid_retry.clone()),
                            retry_prompt.clone(),
                            Vec::new(),
                            None,
                            None,
                        ),
                        |_st, _res, _tx| {},
                    );
                }),
            );
        }

        act = act.child(
            button_with(
                cx,
                "Switch model",
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs).key(format!(
                    "session/{}/err-switch-model/{}",
                    ctx.session_id, entry.id
                )),
            )
            .on_press(|st: &mut State, _tx: &mut Tx| {
                st.meta.open_model_menu(false);
            }),
        );

        Some(act)
    } else {
        None
    };

    let mut card = col()
        .key(format!(
            "session/{}/error-card/{}",
            ctx.session_id, entry.id
        ))
        .w_full()
        .min_w(0.0)
        .padding(14.0)
        .gap(8.0)
        .radius(radius::LG)
        .fill(t.status_danger_bg)
        .border(1.0, t.status_danger_border.alpha(0.55))
        .child(header)
        .child(body);

    if let Some(f) = file_row {
        card = card.child(f);
    }
    if let Some(h) = hint_el {
        card = card.child(h);
    }
    if let Some(r) = raw_section {
        card = card.child(r);
    }
    if let Some(a) = actions {
        card = card.child(a);
    }

    card
}

fn view_chip(t: &Tok, label: &str, bg: Color, fg: Color) -> El {
    el()
        .px(6.0)
        .py(1.0)
        .radius(radius::FULL)
        .fill(bg)
        .border(1.0, t.status_danger_border.alpha(0.3))
        .child(
            text(label)
                .font(text_px(10.0, 14.0, weight::SEMIBOLD))
                .color(fg),
        )
}

fn view_mono_chip(_t: &Tok, label: &str, bg: Color, fg: Color) -> El {
    el()
        .px(6.0)
        .py(1.0)
        .radius(radius::SM)
        .fill(bg)
        .child(
            text(label)
                .font(text_xs_mono(weight::MEDIUM))
                .color(fg),
        )
}

fn last_user_message_text(s: &State, session_id: &str) -> Option<String> {
    let slice = s.session.slices.get(session_id)?;
    slice.entries.iter().rev().find_map(|e| {
        if e.removed {
            return None;
        }
        match &e.kind {
            EntryKind::User { text, .. } if !text.trim().is_empty() => Some(text.clone()),
            _ => None,
        }
    })
}
