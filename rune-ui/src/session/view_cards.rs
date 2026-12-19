//! Ports of:
//! - `crates/desktop/ui/src/components/chat/WebViewCard.tsx`
//! - `crates/desktop/ui/src/components/chat/PtyViewCard.tsx`
//! - `crates/desktop/ui/src/components/chat/WindowViewCard.tsx`
//! - `crates/desktop/ui/src/components/chat/NoteViewCard.tsx`
//! - `crates/desktop/ui/src/components/chat/WhiteboardViewCard.tsx`
//! - `crates/desktop/ui/src/components/chat/DesktopHandoffCard.tsx`
//! - `crates/desktop/ui/src/components/chat/BrowserLive.tsx`
//! - `crates/desktop/ui/src/components/chat/BrowserTargets.tsx`
//! - `crates/desktop/ui/src/components/chat/TerminalViewer.tsx` (read-only ANSI log stream via `rune_kit::ansi_log::AnsiLogView`)
//!
//! Decoupling invariant: never imports `trellis` directly; opens panes via `crate::panes::open_tile`.

use rune::{Cursor, Cx, El, TextStyle, Tx, col, el, row, text};
use rune_kit::ansi_log::{AnsiLog, AnsiLogView, AnsiPalette};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, font, tok};
use crate::theme_kit;
use crate::ui::{
    ButtonProps, ButtonSize, ButtonVariant, DropdownEntry, DropdownMenuItemProps,
    DropdownMenuProps, button_with, dropdown_menu_item, dropdown_menu_with, text_sm_medium,
    text_xs, text_xs_medium,
};
use crate::wire::methods;

// ---------------------------------------------------------------------------
// Typography & small layout helpers
// ---------------------------------------------------------------------------

fn text_11(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::SANS)
}

fn text_11_mono(weight: f32) -> TextStyle {
    TextStyle::new(11.0, weight).lh(15.0).family(font::MONO)
}

fn text_12_mono(weight: f32) -> TextStyle {
    TextStyle::new(12.0, weight).lh(16.0).family(font::MONO)
}

fn extract_output_text(output: &Option<Value>) -> Option<String> {
    let val = output.as_ref()?;
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Object(map) => {
            if let Some(s) = map.get("output").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            if let Some(s) = map.get("text").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            serde_json::to_string(val).ok()
        }
        other => serde_json::to_string(other).ok(),
    }
}

fn is_tool_error(status: ToolStatus, output: &Option<Value>) -> bool {
    status == ToolStatus::Error
        || output
            .as_ref()
            .and_then(|o| o.get("isError").or_else(|| o.get("is_error")))
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn chip(label: impl Into<String>, fg: rune::Color, bg: rune::Color, border: rune::Color) -> El {
    el().px(6.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .child(text(label.into()).font(text_11(500.0)).color(fg))
}

fn live_badge(t: &Tok, running: bool, done_label: &str) -> El {
    let (dot_color, fg, bg, border, label) = if running {
        (
            t.status_success_fg,
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
            "Live",
        )
    } else {
        (
            t.fg_tertiary,
            t.fg_secondary,
            t.bg_layer_2.alpha(0.6),
            t.border_subtle,
            done_label,
        )
    };
    row()
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .child(el().w(6.0).h(6.0).radius(3.0).fill(dot_color))
        .child(text(label).font(text_11(500.0)).color(fg))
}

/// Shared compact show-card shell (`border border-border-subtle bg-background rounded-xl px-4 py-3 my-2`).
fn show_card_shell(
    key: String,
    t: &Tok,
    icon: El,
    title: String,
    chips: Vec<El>,
    subtitle: Option<String>,
    actions: Vec<El>,
    error_text: Option<String>,
    extra_body: Option<El>,
) -> El {
    let mut title_row = row().items_center().flex_wrap().gap(6.0).min_w(0.0);
    title_row = title_row.child(
        text(title)
            .font(text_sm_medium())
            .color(t.fg_primary)
            .truncate()
            .min_w(0.0),
    );
    for c in chips {
        title_row = title_row.child(c);
    }

    let mut left_text = col().gap(2.0).min_w(0.0).grow(1.0).child(title_row);
    if let Some(sub) = subtitle {
        if !sub.is_empty() {
            left_text = left_text.child(
                text(sub)
                    .font(text_11_mono(400.0))
                    .color(t.fg_secondary)
                    .truncate()
                    .min_w(0.0),
            );
        }
    }

    let mut actions_row = row().items_center().gap(6.0).shrink();
    for act in actions {
        actions_row = actions_row.child(act);
    }

    let top = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(12.0)
        .child(
            row()
                .items_center()
                .gap(10.0)
                .min_w(0.0)
                .grow(1.0)
                .child(
                    el().w(28.0)
                        .h(28.0)
                        .radius(8.0)
                        .fill(t.bg_layer_1)
                        .border(1.0, t.border_subtle)
                        .center()
                        .shrink()
                        .child(icon),
                )
                .child(left_text),
        )
        .child(actions_row);

    let mut card = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(14.0)
        .py(10.0)
        .gap(8.0)
        .radius(12.0)
        .fill(t.background)
        .border(1.0, t.border_subtle)
        .child(top);

    if let Some(err) = error_text {
        if !err.trim().is_empty() {
            card = card.child(
                el().w_full()
                    .px(10.0)
                    .py(6.0)
                    .radius(8.0)
                    .fill(t.status_danger_bg)
                    .border(1.0, t.status_danger_border)
                    .child(
                        text(err)
                            .font(text_12_mono(400.0))
                            .color(t.status_danger_fg)
                            .w_full()
                            .wrap()
                            .selectable(true),
                    ),
            );
        }
    }

    if let Some(body) = extra_body {
        card = card.child(body);
    }

    card
}

fn tile_open_state(s: &State, key_prefix: &str) -> bool {
    s.panes
        .tiles
        .values()
        .any(|rec| rec.key == key_prefix || rec.id == key_prefix)
}

fn parse_query_params(raw: &str) -> Vec<(String, String)> {
    raw.split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            Some((k.trim().to_owned(), url_decode_simple(v.trim())))
        })
        .collect()
}

fn url_decode_simple(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h1 = (bytes[i + 1] as char).to_digit(16);
            let h2 = (bytes[i + 2] as char).to_digit(16);
            if let (Some(a), Some(b)) = (h1, h2) {
                out.push(((a << 4) | b) as u8);
                i += 3;
                continue;
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// Port of `WindowViewCard.tsx:splitEnginePrefix` (`"engine:id"` -> `(Some("engine"), "id")`).
pub fn split_engine_prefix(raw: &str) -> (Option<&str>, &str) {
    if let Some((eng, rest)) = raw.split_once(':') {
        if !eng.is_empty() && !rest.is_empty() && !eng.contains('/') {
            return (Some(eng), rest);
        }
    }
    (None, raw)
}

// ---------------------------------------------------------------------------
// 1. WebViewCard (`show_web`) — Port of `WebViewCard.tsx`
// ---------------------------------------------------------------------------

struct WebReceipt {
    id: String,
    title: String,
    url: String,
    has_tile_id: bool,
}

/// Parse the `show_web` receipt line matching `WebViewCard.tsx`:
/// `^web view opened · <title> · <url> · tile web:<id>`
/// with graceful fallback to the tool `input` (`url`, `title`, `id`) while running.
fn parse_web_receipt(input: &Value, output: Option<&str>) -> WebReceipt {
    let mut title = input
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut url = input
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut id = input
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut has_tile_id = !id.is_empty();

    if let Some(out) = output {
        let first = out.lines().next().unwrap_or(out).trim();
        let lower = first.to_ascii_lowercase();
        if let Some(tile_idx) = lower.rfind(" · tile web:") {
            let after_tile = first[tile_idx + " · tile web:".len()..].trim();
            let parsed_id = after_tile.split_whitespace().next().unwrap_or("").trim();
            if !parsed_id.is_empty() {
                id = parsed_id.to_owned();
                has_tile_id = true;
            }
            let before_tile = &first[..tile_idx];
            if let Some(url_sep) = before_tile.rfind(" · ") {
                let parsed_url = before_tile[url_sep + " · ".len()..].trim();
                if !parsed_url.is_empty() {
                    url = parsed_url.to_owned();
                }
                let head = &before_tile[..url_sep];
                if let Some(title_sep) = head.find(" · ") {
                    let prefix = head[..title_sep].trim().to_ascii_lowercase();
                    if prefix == "web view opened" {
                        let parsed_title = head[title_sep + " · ".len()..].trim();
                        if !parsed_title.is_empty() {
                            title = parsed_title.to_owned();
                        }
                    }
                }
            }
        } else {
            let parts: Vec<&str> = first.split('·').map(str::trim).collect();
            for part in &parts {
                if let Some(rest) = part.strip_prefix("tile web:") {
                    let parsed = rest.split_whitespace().next().unwrap_or("").trim();
                    if !parsed.is_empty() {
                        id = parsed.to_owned();
                        has_tile_id = true;
                    }
                } else if part.starts_with("http://") || part.starts_with("https://") {
                    url = (*part).to_owned();
                }
            }
            if parts.len() >= 2 && parts[0].to_ascii_lowercase().contains("web view opened") {
                let cand = parts[1];
                if !cand.is_empty()
                    && !cand.starts_with("http://")
                    && !cand.starts_with("https://")
                {
                    title = cand.to_owned();
                }
            }
        }
    }

    if let Some(norm) = crate::panes::web_frame::normalize_http_url(&url) {
        url = norm;
    }

    if title.is_empty() {
        title = if !url.is_empty() {
            host_of(&url).unwrap_or_else(|| url.clone())
        } else {
            "Web view".to_owned()
        };
    }
    if id.is_empty() {
        id = if !url.is_empty() {
            url.clone()
        } else {
            "web".to_owned()
        };
    }

    WebReceipt {
        id,
        title,
        url,
        has_tile_id,
    }
}

/// Ensure `s.panes.web_views` holds an entry for `web_id` without clobbering a live pane's
/// navigated URL/title if it is already open.
fn ensure_web_entry(s: &mut State, session_id: &str, web_id: &str, url: &str, title: &str) {
    let entry = s
        .panes
        .web_views
        .entry(web_id.to_owned())
        .or_insert_with(|| crate::panes::WebViewEntry {
            id: web_id.to_owned(),
            session: session_id.to_owned(),
            url: url.to_owned(),
            title: title.to_owned(),
            loading: true,
            can_go_back: false,
            can_go_forward: false,
        });
    if entry.session.is_empty() && !session_id.is_empty() {
        entry.session = session_id.to_owned();
    }
    if entry.url.trim().is_empty() && !url.is_empty() {
        entry.url = url.to_owned();
    }
    if entry.title.trim().is_empty() && !title.is_empty() {
        entry.title = title.to_owned();
    }
}

fn web_view_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let receipt = parse_web_receipt(input, out_text.as_deref());
    let leaf = format!("web:{}", receipt.id);
    let in_panes = s.panes.leaves.iter().any(|l| l == &leaf);
    let in_popout = s
        .panes
        .popouts
        .values()
        .any(|target| matches!(target, crate::panes::PopoutTarget::Web { id, .. } if id == &receipt.id));
    let is_open = in_panes || in_popout;
    let running = status == ToolStatus::Running;

    // Prefer the live navigated title/URL when the pane is open.
    let live_entry = s.panes.web_views.get(&receipt.id);
    let display_title = live_entry
        .map(|w| w.title.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&receipt.title)
        .to_owned();
    let display_url = live_entry
        .map(|w| w.url.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&receipt.url)
        .to_owned();

    let mut chips = vec![live_badge(&t, running || is_open, "Closed")];
    if let Some(host) = host_of(&display_url) {
        chips.push(chip(
            host,
            t.fg_secondary,
            t.bg_layer_1,
            t.border_subtle,
        ));
    }

    let mut actions = Vec::new();
    let can_open_external = crate::panes::web_frame::normalize_http_url(&display_url);
    if let Some(ext_url) = can_open_external.clone() {
        actions.push(
            button_with(
                cx,
                vec![icons::external_link(12.0, t.foreground)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("view-card/web/ext/{call_id}"))
                    .a11y_label("Open in browser"),
            )
            .help("Open in browser")
            .press_on_return()
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&ext_url);
            }),
        );
    }

    // Pop-out in new window button (mirrors WebViewCard.tsx)
    if crate::panes::lib_popout::can_popout() && !display_url.is_empty() && !err {
        let sid_pop = ctx.session_id.to_owned();
        let pop_id = receipt.id.clone();
        let pop_url = display_url.clone();
        let pop_title = display_title.clone();
        actions.push(
            button_with(
                cx,
                vec![icons::app_window(12.0, t.foreground)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("view-card/web/popout/{call_id}"))
                    .a11y_label("Open in new window"),
            )
            .help("Open in new window")
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                ensure_web_entry(st, &sid_pop, &pop_id, &pop_url, &pop_title);
                let _ = crate::panes::lib_popout::open_popout(
                    st,
                    crate::panes::PopoutTarget::Web {
                        id: pop_id.clone(),
                        url: pop_url.clone(),
                        title: pop_title.clone(),
                    },
                    tx,
                );
            }),
        );
    }

    // Focus / Reopen button opening the real `web:<id>` WebFrame pane (never TileKind::Browser)
    if !err && (receipt.has_tile_id || !display_url.is_empty()) {
        let sid = ctx.session_id.to_owned();
        let web_id = receipt.id.clone();
        let web_url = display_url.clone();
        let web_title = display_title.clone();
        let open_label = if is_open { "Focus" } else { "Reopen" };
        let open_icon = if is_open {
            icons::eye(12.0, t.foreground)
        } else {
            icons::rotate_ccw(12.0, t.foreground)
        };
        actions.push(
            button_with(
                cx,
                vec![
                    open_icon,
                    text(open_label)
                        .font(text_xs_medium())
                        .color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("view-card/web/open/{call_id}"))
                    .disabled(running && !receipt.has_tile_id)
                    .has_svg(true),
            )
            .press_on_return()
            .on_press(move |st: &mut State, tx: &mut Tx| {
                ensure_web_entry(st, &sid, &web_id, &web_url, &web_title);
                let popped_now = st.panes.popouts.values().any(|target| {
                    matches!(target, crate::panes::PopoutTarget::Web { id, .. } if id == &web_id)
                });
                if popped_now {
                    let _ = crate::panes::lib_popout::open_popout(
                        st,
                        crate::panes::PopoutTarget::Web {
                            id: web_id.clone(),
                            url: web_url.clone(),
                            title: web_title.clone(),
                        },
                        tx,
                    );
                } else {
                    if !crate::panes::lib_panes::place_web(st, &sid, &web_id) {
                        if !sid.is_empty() {
                            crate::panes::open_chat(st, sid.clone(), tx);
                            let _ = crate::panes::lib_panes::place_web(st, &sid, &web_id);
                        }
                    }
                }
            }),
        );
    }

    show_card_shell(
        format!("view-card/web/{call_id}"),
        &t,
        if running {
            icons::loader_2(15.0, t.fg_secondary)
        } else {
            icons::globe(15.0, t.fg_secondary)
        },
        display_title,
        chips,
        if display_url.is_empty() {
            None
        } else {
            Some(display_url)
        },
        actions,
        if err { out_text } else { None },
        None,
    )
}

// ---------------------------------------------------------------------------
// 2. PtyViewCard (`show_pty`)
// ---------------------------------------------------------------------------

struct PtyReceipt {
    is_job: bool,
    id: String,
    title: String,
    engine: Option<String>,
    owner_only: bool,
    finished: bool,
    inline_log: Option<String>,
}

fn parse_pty_receipt(input: &Value, output: Option<&str>, status: ToolStatus) -> PtyReceipt {
    let mut is_job = input
        .get("job_id")
        .or_else(|| input.get("job"))
        .and_then(Value::as_str)
        .is_some();
    let mut id = input
        .get("terminal_id")
        .or_else(|| input.get("job_id"))
        .or_else(|| input.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut title = input
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut engine = input
        .get("engine")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut owner_only = false;
    let mut finished = status != ToolStatus::Running;
    let mut inline_log: Option<String> = None;

    if let Some(out) = output {
        let mut lines = out.lines();
        if let Some(first) = lines.next() {
            let lower = first.to_ascii_lowercase();
            if lower.contains("job view opened") {
                is_job = true;
            }
            if lower.contains("has finished") || out.contains("The job has finished") {
                finished = true;
            }
            let parts: Vec<&str> = first.split('·').map(str::trim).collect();
            if parts.len() >= 2 && (lower.contains("pty view opened") || lower.contains("job view opened")) {
                if !parts[1].is_empty() && !parts[1].starts_with("tile ") {
                    title = parts[1].to_owned();
                }
            }
            for part in parts {
                if let Some(rest) = part
                    .strip_prefix("tile terminal:")
                    .or_else(|| part.strip_prefix("tile pty:"))
                {
                    let (raw_id, query) = rest.split_once('?').unwrap_or((rest, ""));
                    id = raw_id.trim().to_owned();
                    for (k, v) in parse_query_params(query) {
                        if k == "engine" && !v.is_empty() {
                            engine = Some(v);
                        } else if k == "owner" && (v == "1" || v == "true") {
                            owner_only = true;
                        }
                    }
                } else if let Some(rest) = part.strip_prefix("tile job:") {
                    is_job = true;
                    let (raw_id, query) = rest.split_once('?').unwrap_or((rest, ""));
                    id = raw_id.trim().to_owned();
                    for (k, v) in parse_query_params(query) {
                        if k == "engine" && !v.is_empty() {
                            engine = Some(v);
                        } else if k == "owner" && (v == "1" || v == "true") {
                            owner_only = true;
                        }
                    }
                }
            }
        }
        let rest_lines: Vec<&str> = lines.collect();
        let rest_joined = rest_lines.join("\n").trim().to_owned();
        if !rest_joined.is_empty() && !rest_joined.eq_ignore_ascii_case("The job has finished.") {
            inline_log = Some(rest_joined);
        }
    }

    if title.is_empty() {
        title = if is_job {
            format!("Job {}", if id.is_empty() { "log" } else { &id })
        } else {
            format!("Terminal {}", if id.is_empty() { "session" } else { &id })
        };
    }

    PtyReceipt {
        is_job,
        id,
        title,
        engine,
        owner_only,
        finished,
        inline_log,
    }
}

fn pty_view_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let receipt = parse_pty_receipt(input, out_text.as_deref(), status);

    let tile_key = if receipt.is_job {
        format!("job:{}", receipt.id)
    } else {
        format!("terminal:{}", receipt.id)
    };
    let is_open = tile_open_state(s, &tile_key);
    let is_live = status == ToolStatus::Running || !receipt.finished;

    let mut chips = vec![live_badge(
        &t,
        is_live,
        if receipt.is_job { "Finished" } else { "Stopped" },
    )];
    if let Some(eng) = &receipt.engine {
        chips.push(chip(eng.clone(), t.fg_secondary, t.bg_layer_1, t.border_subtle));
    }
    if receipt.owner_only {
        chips.push(chip(
            "Owner only",
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
        ));
    }

    let subtitle = if receipt.id.is_empty() {
        None
    } else if receipt.is_job {
        Some(format!(
            "{} · log · {}",
            receipt.id,
            if is_live { "running" } else { "finished" }
        ))
    } else {
        Some(format!("terminal:{}", receipt.id))
    };

    let log_toggle_key = format!("view-card/pty-log/{call_id}");
    let log_open = s.ui.is_open(&log_toggle_key);

    let mut actions = Vec::new();
    if receipt.inline_log.is_some() {
        let lk = log_toggle_key.clone();
        actions.push(
            button_with(
                cx,
                if log_open { "Hide log" } else { "Show log" },
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
                    .key(format!("view-card/pty/log-btn/{call_id}")),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.toggle(lk.clone());
                tx.instant();
            }),
        );
    }

    let sid = ctx.session_id.to_owned();
    let kind = if receipt.is_job {
        TileKind::Jobs
    } else {
        TileKind::Terminals
    };
    let open_key = tile_key.clone();
    let open_title = receipt.title.clone();
    let open_id = receipt.id.clone();
    let open_engine = receipt.engine.clone();
    actions.push(
        button_with(
            cx,
            vec![
                icons::panel_right(12.0, t.foreground),
                text(if is_open { "Focus" } else { "Open in pane" })
                    .font(text_xs_medium())
                    .color(t.foreground),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("view-card/pty/open/{call_id}"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let props = json!({
                "id": open_id,
                "engine": open_engine,
            });
            let _ = crate::panes::open_tile(
                s,
                kind,
                sid.clone(),
                Some(open_key.clone()),
                open_title.clone(),
                props,
                Some(DropEdge::Right),
                tx,
            );
        }),
    );

    let extra_body = if log_open {
        receipt
            .inline_log
            .as_deref()
            .map(|ansi| view_job_log(s, cx, &format!("pty-{call_id}"), ansi, is_live))
    } else {
        None
    };

    show_card_shell(
        format!("view-card/pty/{call_id}"),
        &t,
        if receipt.is_job {
            icons::scroll_text(15.0, t.fg_secondary)
        } else {
            icons::square_terminal(15.0, t.fg_secondary)
        },
        receipt.title,
        chips,
        subtitle,
        actions,
        if err { out_text } else { None },
        extra_body,
    )
}

// ---------------------------------------------------------------------------
// 3. WindowViewCard (`show_window`, `show_desktop`)
// ---------------------------------------------------------------------------

struct WindowReceipt {
    is_desktop: bool,
    window_id: String,
    title: String,
    app: Option<String>,
    engine: Option<String>,
    interactive: bool,
}

fn parse_window_receipt(tool_name: &str, input: &Value, output: Option<&str>) -> WindowReceipt {
    let mut is_desktop = tool_name == "show_desktop";
    let mut raw_id = input
        .get("window_id")
        .or_else(|| input.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut title = input
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut app = input
        .get("app")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut engine = input
        .get("engine")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut interactive = input
        .get("interactive")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    if let Some(out) = output {
        let first = out.lines().next().unwrap_or(out);
        let lower = first.to_ascii_lowercase();
        if lower.contains("desktop view opened") {
            is_desktop = true;
        }
        let parts: Vec<&str> = first.split('·').map(str::trim).collect();
        if parts.len() >= 2
            && (lower.contains("window view opened") || lower.contains("desktop view opened"))
        {
            if !parts[1].is_empty() && !parts[1].starts_with("tile ") {
                title = parts[1].to_owned();
            }
        }
        for part in parts {
            if let Some(rest) = part.strip_prefix("tile window:") {
                let (id_part, query) = rest.split_once('?').unwrap_or((rest, ""));
                raw_id = id_part.trim().to_owned();
                for (k, v) in parse_query_params(query) {
                    match k.as_str() {
                        "app" if !v.is_empty() => app = Some(v),
                        "engine" if !v.is_empty() => engine = Some(v),
                        "interactive" => interactive = v != "0" && v != "false",
                        _ => {}
                    }
                }
            }
        }
    }

    let (prefixed_engine, clean_id) = split_engine_prefix(&raw_id);
    if engine.is_none() {
        engine = prefixed_engine.map(str::to_owned);
    }
    let window_id = clean_id.to_owned();
    if title.is_empty() {
        title = if is_desktop {
            "Desktop view".to_owned()
        } else {
            app.clone().unwrap_or_else(|| "Window view".to_owned())
        };
    }

    WindowReceipt {
        is_desktop,
        window_id,
        title,
        app,
        engine,
        interactive,
    }
}

fn window_view_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    tool_name: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let receipt = parse_window_receipt(tool_name, input, out_text.as_deref());

    let tile_key = format!("window:{}", receipt.window_id);
    let is_open = tile_open_state(s, &tile_key);

    let mut chips = vec![live_badge(
        &t,
        status == ToolStatus::Running || is_open,
        "Stopped",
    )];
    if let Some(eng) = &receipt.engine {
        chips.push(chip(eng.clone(), t.fg_secondary, t.bg_layer_1, t.border_subtle));
    }
    if !receipt.interactive {
        chips.push(chip(
            "view-only",
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
        ));
    }

    let subtitle = match (&receipt.app, receipt.window_id.is_empty()) {
        (Some(app), false) => Some(format!("{app} · {}", receipt.window_id)),
        (Some(app), true) => Some(app.clone()),
        (None, false) => Some(receipt.window_id.clone()),
        (None, true) => None,
    };

    let sid = ctx.session_id.to_owned();
    let wid = receipt.window_id.clone();
    let wtitle = receipt.title.clone();
    let wapp = receipt.app.clone();
    let weng = receipt.engine.clone();
    let winter = receipt.interactive;
    let wdesk = receipt.is_desktop;

    let open_btn = button_with(
        cx,
        vec![
            icons::panel_right(12.0, t.foreground),
            text(if is_open { "Focus" } else { "Open in pane" })
                .font(text_xs_medium())
                .color(t.foreground),
        ],
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("view-card/window/open/{call_id}"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let props = json!({
            "windowId": wid,
            "app": wapp,
            "engine": weng,
            "interactive": winter,
            "desktop": wdesk,
        });
        let _ = crate::panes::open_tile(
            s,
            TileKind::Window,
            sid.clone(),
            Some(tile_key.clone()),
            wtitle.clone(),
            props,
            Some(DropEdge::Right),
            tx,
        );
    });

    show_card_shell(
        format!("view-card/window/{call_id}"),
        &t,
        if receipt.is_desktop {
            icons::monitor(15.0, t.fg_secondary)
        } else {
            icons::app_window(15.0, t.fg_secondary)
        },
        receipt.title,
        chips,
        subtitle,
        vec![open_btn],
        if err { out_text } else { None },
        None,
    )
}

// ---------------------------------------------------------------------------
// 4. NoteViewCard (`show_note`)
// ---------------------------------------------------------------------------

struct NoteReceipt {
    doc: String,
    block: Option<String>,
    title: String,
}

fn parse_note_receipt(input: &Value, output: Option<&str>) -> NoteReceipt {
    let mut doc = input
        .get("doc")
        .or_else(|| input.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut block = input
        .get("block")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut title = input
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();

    if let Some(out) = output {
        let first = out.lines().next().unwrap_or(out);
        let parts: Vec<&str> = first.split('·').map(str::trim).collect();
        if parts.len() >= 2 && parts[0].to_ascii_lowercase().contains("note view opened") {
            if !parts[1].is_empty() && !parts[1].starts_with("tile ") {
                title = parts[1].to_owned();
            }
        }
        for part in parts {
            if let Some(rest) = part.strip_prefix("tile note:") {
                let (d, b) = rest.split_once('#').unwrap_or((rest, ""));
                doc = d.trim().to_owned();
                if !b.trim().is_empty() {
                    block = Some(b.trim().to_owned());
                }
            }
        }
    }

    if title.is_empty() {
        title = if doc.is_empty() {
            "Note".to_owned()
        } else {
            doc.clone()
        };
    }

    NoteReceipt { doc, block, title }
}

fn note_view_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let receipt = parse_note_receipt(input, out_text.as_deref());
    let tile_key = format!("note:{}", receipt.doc);
    let is_open = tile_open_state(s, &tile_key);

    let mut chips = Vec::new();
    if let Some(blk) = &receipt.block {
        chips.push(chip(
            format!("#{blk}"),
            t.fg_secondary,
            t.bg_layer_1,
            t.border_subtle,
        ));
    }

    let sid = ctx.session_id.to_owned();
    let doc_id = receipt.doc.clone();
    let blk = receipt.block.clone();
    let title = receipt.title.clone();

    let open_btn = button_with(
        cx,
        vec![
            icons::panel_right(12.0, t.foreground),
            text(if is_open { "Focus" } else { "Open in pane" })
                .font(text_xs_medium())
                .color(t.foreground),
        ],
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("view-card/note/open/{call_id}"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let props = json!({
            "docId": doc_id,
            "block": blk,
        });
        let _ = crate::panes::open_tile(
            s,
            TileKind::Note,
            sid.clone(),
            Some(tile_key.clone()),
            title.clone(),
            props,
            Some(DropEdge::Right),
            tx,
        );
    });

    show_card_shell(
        format!("view-card/note/{call_id}"),
        &t,
        icons::file_text(15.0, t.fg_secondary),
        receipt.title,
        chips,
        if receipt.doc.is_empty() {
            None
        } else {
            Some(format!("note:{}", receipt.doc))
        },
        vec![open_btn],
        if err { out_text } else { None },
        None,
    )
}

// ---------------------------------------------------------------------------
// 5. WhiteboardViewCard (`show_whiteboard`, `wb_create`)
// ---------------------------------------------------------------------------

struct WhiteboardReceipt {
    doc: String,
    title: String,
    created: bool,
    card_count: Option<u32>,
}

fn parse_whiteboard_receipt(tool_name: &str, input: &Value, output: Option<&str>) -> WhiteboardReceipt {
    let created = tool_name == "wb_create";
    let mut doc = input
        .get("doc")
        .or_else(|| input.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut title = input
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut card_count: Option<u32> = None;

    if let Some(out) = output {
        // Parse quoted title `"..."`
        if let Some(first_q) = out.find('"') {
            if let Some(rel_end) = out[first_q + 1..].find('"') {
                let quoted = out[first_q + 1..first_q + 1 + rel_end].trim();
                if !quoted.is_empty() {
                    title = quoted.to_owned();
                }
            }
        }
        if let Some(idx) = out.find("theuth://whiteboards/") {
            let tail = &out[idx + "theuth://whiteboards/".len()..];
            let token = tail
                .split(|c: char| c.is_whitespace() || c == ')' || c == ']' || c == ',')
                .next()
                .unwrap_or("");
            if !token.is_empty() {
                doc = token.to_owned();
            }
        } else if let Some(idx) = out.find("wb_") {
            let tail = &out[idx..];
            let token = tail
                .split(|c: char| c.is_whitespace() || c == '—' || c == ',' || c == ')')
                .next()
                .unwrap_or("");
            if !token.is_empty() {
                doc = token.to_owned();
            }
        }
        // Look for `<N> cards` or `<N> card`
        for win in out.split_whitespace().collect::<Vec<_>>().windows(2) {
            if win[1].starts_with("card") {
                if let Ok(n) = win[0].parse::<u32>() {
                    card_count = Some(n);
                    break;
                }
            }
        }
    }

    if title.is_empty() {
        title = if doc.is_empty() {
            "Whiteboard".to_owned()
        } else {
            doc.clone()
        };
    }

    WhiteboardReceipt {
        doc,
        title,
        created,
        card_count,
    }
}

fn whiteboard_view_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    tool_name: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let receipt = parse_whiteboard_receipt(tool_name, input, out_text.as_deref());
    let tile_key = format!("whiteboard:{}", receipt.doc);
    let is_open = tile_open_state(s, &tile_key);

    let subtitle = match (receipt.created, receipt.card_count) {
        (true, Some(n)) => Some(format!(
            "New whiteboard · {n} {}",
            if n == 1 { "card" } else { "cards" }
        )),
        (true, None) => Some("New whiteboard".to_owned()),
        (false, Some(0)) => Some("Whiteboard · empty".to_owned()),
        (false, Some(n)) => Some(format!(
            "Whiteboard · {n} {}",
            if n == 1 { "card" } else { "cards" }
        )),
        (false, None) => Some("Whiteboard".to_owned()),
    };

    let sid = ctx.session_id.to_owned();
    let doc_id = receipt.doc.clone();
    let title = receipt.title.clone();

    let open_btn = button_with(
        cx,
        vec![
            icons::panel_right(12.0, t.foreground),
            text(if is_open { "Focus" } else { "Open in pane" })
                .font(text_xs_medium())
                .color(t.foreground),
        ],
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("view-card/wb/open/{call_id}"))
            .has_svg(true),
    )
    .on_press(move |s: &mut State, tx: &mut Tx| {
        let props = json!({ "docId": doc_id });
        let _ = crate::panes::open_tile(
            s,
            TileKind::Whiteboard,
            sid.clone(),
            Some(tile_key.clone()),
            title.clone(),
            props,
            Some(DropEdge::Right),
            tx,
        );
    });

    show_card_shell(
        format!("view-card/wb/{call_id}"),
        &t,
        icons::presentation(15.0, t.fg_secondary),
        receipt.title,
        Vec::new(),
        subtitle,
        vec![open_btn],
        if err { out_text } else { None },
        None,
    )
}

// ---------------------------------------------------------------------------
// 6. DesktopHandoffCard (`desktop_handoff`)
// ---------------------------------------------------------------------------

fn desktop_handoff_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let reason = input
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("Waiting for you on the desktop")
        .trim()
        .to_owned();
    let url = input
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned);
    let handoff_id = input
        .get("handoff_id")
        .or_else(|| input.get("id"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| call_id.to_owned());

    let resolved_key = format!("view-card/handoff-res/{call_id}");
    let local_decision = s.ui.highlighted(&resolved_key);

    let outcome_state = if let Some(dec) = local_decision {
        dec
    } else if status == ToolStatus::Running {
        "waiting"
    } else if let Some(txt) = out_text.as_deref() {
        let low = txt.to_ascii_lowercase();
        if low.contains("cancelled") || low.contains("canceled") {
            "cancelled"
        } else if low.contains("timeout") || low.contains("timed out") {
            "timeout"
        } else if low.contains("proceed_without") || low.contains("proceed without") {
            "proceed_without"
        } else if low.contains("done") || low.contains("completed") || status == ToolStatus::Done {
            "done"
        } else {
            "ended"
        }
    } else {
        "ended"
    };

    let (heading, pill_label, pill_fg, pill_bg, pill_border) = match outcome_state {
        "waiting" => (
            "Your turn on the desktop",
            "Waiting",
            t.status_info_fg,
            t.status_info_bg,
            t.status_info_border,
        ),
        "done" => (
            "Desktop handoff completed",
            "Done",
            t.status_success_fg,
            t.status_success_bg,
            t.status_success_border,
        ),
        "cancelled" => (
            "Desktop handoff cancelled",
            "Cancelled",
            t.status_danger_fg,
            t.status_danger_bg,
            t.status_danger_border,
        ),
        "timeout" => (
            "Desktop handoff timed out",
            "Timed out",
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
        ),
        "proceed_without" => (
            "Proceeded without handoff",
            "Skipped",
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
        ),
        _ => (
            "Desktop handoff ended",
            "Ended",
            t.fg_secondary,
            t.bg_layer_2,
            t.border_subtle,
        ),
    };

    let mut action_row = row().items_center().flex_wrap().gap(6.0);
    if let Some(link) = url {
        action_row = action_row.child(
            button_with(
                cx,
                vec![
                    icons::external_link(12.0, t.foreground),
                    text("Open page").font(text_xs_medium()).color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("view-card/handoff/url/{call_id}"))
                    .has_svg(true),
            )
            .on_press(move |_s: &mut State, tx: &mut Tx| {
                let _ = tx.open_url(&link);
            }),
        );
    }

    if outcome_state == "waiting" && !ctx.read_only {
        let hid_done = handoff_id.clone();
        let rk_done = resolved_key.clone();
        action_row = action_row.child(
            button_with(
                cx,
                vec![
                    icons::check(12.0, t.primary_foreground),
                    text("Done").font(text_xs_medium()).color(t.primary_foreground),
                ],
                ButtonProps::new(ButtonVariant::Default, ButtonSize::Xs)
                    .key(format!("view-card/handoff/done/{call_id}"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_highlighted(rk_done.clone(), "done");
                s.rpc.call::<methods::HandoffResolve>(
                    (hid_done.clone(), "done".to_owned()),
                    |_s, _res, tx| tx.instant(),
                );
                tx.instant();
            }),
        );

        let hid_cancel = handoff_id;
        let rk_cancel = resolved_key;
        action_row = action_row.child(
            button_with(
                cx,
                "Cancel",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("view-card/handoff/cancel/{call_id}")),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_highlighted(rk_cancel.clone(), "cancelled");
                s.rpc.call::<methods::HandoffResolve>(
                    (hid_cancel.clone(), "cancelled".to_owned()),
                    |_s, _res, tx| tx.instant(),
                );
                tx.instant();
            }),
        );
    }

    col()
        .key(format!("view-card/handoff/{call_id}"))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .px(14.0)
        .py(12.0)
        .gap(8.0)
        .radius(12.0)
        .fill(t.status_info_bg)
        .border(1.0, t.status_info_border)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    row()
                        .items_center()
                        .gap(8.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(icons::monitor(15.0, t.status_info_fg))
                        .child(
                            text(heading)
                                .font(text_sm_medium())
                                .color(t.status_info_fg)
                                .truncate()
                                .min_w(0.0),
                        ),
                )
                .child(chip(pill_label, pill_fg, pill_bg, pill_border)),
        )
        .child(
            text(reason)
                .font(text_xs())
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        )
        .child(action_row)
}

// ---------------------------------------------------------------------------
// 7. BrowserLive & BrowserTargets (`BrowserLive.tsx`, `BrowserTargets.tsx`)
// ---------------------------------------------------------------------------

/// Port of `BrowserTargets.tsx`: a browser target host/url extracted from a tool call or live tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserTarget {
    pub id: String,
    pub label: String,
    pub url: String,
    pub active: bool,
}

/// Port of `BrowserTargets.tsx:hostOf` — extract hostname from URL without external crates.
pub fn host_of(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .or_else(|| trimmed.strip_prefix("ws://"))
        .or_else(|| trimmed.strip_prefix("wss://"))?;
    let host_port = rest.split('/').next()?;
    let host = host_port.split('@').next_back().unwrap_or(host_port);
    let host_only = host.split(':').next().unwrap_or(host).trim();
    if host_only.is_empty() {
        None
    } else {
        Some(host_only.to_owned())
    }
}

/// Port of `BrowserTargets.tsx:targetLabel`.
pub fn target_label(target: &BrowserTarget) -> String {
    if !target.label.trim().is_empty() {
        return target.label.clone();
    }
    host_of(&target.url).unwrap_or_else(|| {
        if target.url.is_empty() {
            "Browser tab".to_owned()
        } else {
            target.url.clone()
        }
    })
}

/// Port of `BrowserTargets.tsx:browserTargets` — parse target list from tool input/output/panes.
pub fn browser_targets(s: &State, input: &Value, output: &Option<Value>) -> Vec<BrowserTarget> {
    let mut out = Vec::new();
    if let Some(arr) = output
        .as_ref()
        .and_then(|o| o.get("tabs").or_else(|| o.get("targets")))
        .and_then(Value::as_array)
    {
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else { continue };
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let label = obj
                .get("title")
                .or_else(|| obj.get("label"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let id = obj
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("tab-{idx}"));
            let active = obj
                .get("active")
                .and_then(Value::as_bool)
                .unwrap_or(idx == 0);
            out.push(BrowserTarget {
                id,
                label,
                url,
                active,
            });
        }
    }

    if out.is_empty() {
        if let Some(url) = input.get("url").and_then(Value::as_str) {
            if !url.trim().is_empty() {
                out.push(BrowserTarget {
                    id: "current".to_owned(),
                    label: input
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    url: url.trim().to_owned(),
                    active: true,
                });
            }
        }
    }

    if out.is_empty() {
        for wv in s.panes.web_views.values() {
            out.push(BrowserTarget {
                id: wv.id.clone(),
                label: wv.title.clone(),
                url: wv.url.clone(),
                active: false,
            });
        }
    }
    out
}

/// Port of `BrowserTargets.tsx:BrowserTargetsButton` — dropdown listing open browser targets.
pub fn browser_targets_button(
    s: &State,
    cx: &Cx<State>,
    menu_key: &str,
    session_id: &str,
    targets: &[BrowserTarget],
) -> El {
    let t = tok(cx);
    let open = s.ui.is_open(menu_key);
    let trigger = button_with(
        cx,
        vec![
            icons::globe(12.0, t.foreground),
            text(format!("{} {}", targets.len(), if targets.len() == 1 { "target" } else { "targets" }))
                .font(text_xs_medium())
                .color(t.foreground),
            icons::chevron_down(11.0, t.fg_secondary),
        ],
        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
            .key(format!("{menu_key}/trigger"))
            .has_svg(true),
    );

    let entries: Vec<DropdownEntry> = targets
        .iter()
        .map(|target| {
            let sid = session_id.to_owned();
            let tid = target.id.clone();
            let turl = target.url.clone();
            let tlabel = target_label(target);
            DropdownEntry::from(dropdown_menu_item(
                cx,
                menu_key,
                format!("{menu_key}/item/{tid}"),
                tlabel.clone(),
                DropdownMenuItemProps::default().icon(icons::globe(13.0, t.fg_secondary)),
                move |s, tx| {
                    let props = json!({ "targetId": tid, "url": turl });
                    let _ = crate::panes::open_tile(
                        s,
                        TileKind::Browser,
                        sid.clone(),
                        Some(format!("browser:{tid}")),
                        tlabel.clone(),
                        props,
                        Some(DropEdge::Right),
                        tx,
                    );
                },
            ))
        })
        .collect();

    dropdown_menu_with(
        cx,
        menu_key,
        open,
        trigger,
        entries,
        DropdownMenuProps::default().min_width(180.0),
    )
}

fn browser_live_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    call_id: &str,
    input: &Value,
    output: &Option<Value>,
    status: ToolStatus,
) -> El {
    let t = tok(cx);
    let out_text = extract_output_text(output);
    let err = is_tool_error(status, output);
    let targets = browser_targets(s, input, output);
    let active_url = targets
        .first()
        .map(|tg| tg.url.clone())
        .or_else(|| input.get("url").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    let title = targets
        .first()
        .map(target_label)
        .unwrap_or_else(|| "Browser session".to_owned());

    let shot_key = format!("view-card/browser-shot/{call_id}");
    let shot_status = s.ui.highlighted(&shot_key);

    let tile_key = format!("browser:{}", ctx.session_id);
    let is_open = tile_open_state(s, &tile_key);
    let running = status == ToolStatus::Running;

    let mut chips = vec![live_badge(&t, running || is_open, "Idle")];
    if let Some(host) = host_of(&active_url) {
        chips.push(chip(host, t.fg_secondary, t.bg_layer_1, t.border_subtle));
    }
    if let Some(st) = shot_status {
        chips.push(chip(st.to_owned(), t.status_info_fg, t.status_info_bg, t.status_info_border));
    }

    let mut actions = Vec::new();
    if targets.len() > 1 {
        actions.push(browser_targets_button(
            s,
            cx,
            &format!("view-card/browser-targets/{call_id}"),
            ctx.session_id,
            &targets,
        ));
    }

    // Manual screenshot probe via `BrowserScreenshot`
    {
        let sid = ctx.session_id.to_owned();
        let sk = shot_key.clone();
        actions.push(
            button_with(
                cx,
                vec![icons::refresh_cw(12.0, t.foreground)],
                ButtonProps::new(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .key(format!("view-card/browser/refresh/{call_id}"))
                    .a11y_label("Refresh browser snapshot"),
            )
            .help("Refresh browser snapshot")
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_highlighted(sk.clone(), "Refreshing…");
                let sk2 = sk.clone();
                s.rpc
                    .call::<methods::BrowserScreenshot>((sid.clone(),), move |s, res, tx| {
                        match res {
                            Ok(Some(b64)) => {
                                s.ui.set_highlighted(
                                    sk2,
                                    format!("Snapshot ({} KB)", b64.len() / 1024),
                                );
                            }
                            Ok(None) => {
                                s.ui.set_highlighted(sk2, "No frame");
                            }
                            Err(_) => {
                                s.ui.set_highlighted(sk2, "Offline");
                            }
                        }
                        tx.instant();
                    });
                tx.instant();
            }),
        );
    }

    let sid = ctx.session_id.to_owned();
    let url_for_tile = active_url.clone();
    let title_for_tile = title.clone();
    actions.push(
        button_with(
            cx,
            vec![
                icons::panel_right(12.0, t.foreground),
                text(if is_open { "Focus" } else { "Open in pane" })
                    .font(text_xs_medium())
                    .color(t.foreground),
            ],
            ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                .key(format!("view-card/browser/open/{call_id}"))
                .has_svg(true),
        )
        .on_press(move |s: &mut State, tx: &mut Tx| {
            let props = json!({
                "sessionId": sid,
                "url": url_for_tile,
            });
            let _ = crate::panes::open_tile(
                s,
                TileKind::Browser,
                sid.clone(),
                Some(tile_key.clone()),
                title_for_tile.clone(),
                props,
                Some(DropEdge::Right),
                tx,
            );
        }),
    );

    show_card_shell(
        format!("view-card/browser/{call_id}"),
        &t,
        icons::globe(15.0, t.fg_secondary),
        title,
        chips,
        if active_url.is_empty() {
            None
        } else {
            Some(active_url)
        },
        actions,
        if err { out_text } else { None },
        None,
    )
}

// ---------------------------------------------------------------------------
// Public frozen seam 1: `view_show_card`
// ---------------------------------------------------------------------------

/// Dispatches compact show-card rendering for `show_web`, `show_pty`, `show_window`,
/// `show_desktop`, `show_note`, `show_whiteboard`, `wb_create`, `desktop_handoff`,
/// and `browser_*` live preview tools.
pub fn view_show_card(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let EntryKind::Tool {
        call_id,
        name,
        input,
        output,
        status,
        ..
    } = &entry.kind
    else {
        return el().key(format!("view-card/empty/{}", entry.id));
    };

    match name.as_str() {
        "show_web" => web_view_card(s, cx, ctx, call_id, input, output, *status),
        "show_pty" => pty_view_card(s, cx, ctx, call_id, input, output, *status),
        "show_window" | "show_desktop" => {
            window_view_card(s, cx, ctx, call_id, name, input, output, *status)
        }
        "show_note" => note_view_card(s, cx, ctx, call_id, input, output, *status),
        "show_whiteboard" | "wb_create" => {
            whiteboard_view_card(s, cx, ctx, call_id, name, input, output, *status)
        }
        "desktop_handoff" => desktop_handoff_card(s, cx, ctx, call_id, input, output, *status),
        "browser_live" | "browser_show" | "browser_open" | "browser_attach" | "browser_tabs" => {
            browser_live_card(s, cx, ctx, call_id, input, output, *status)
        }
        _ => {
            let t = tok(cx);
            let out_text = extract_output_text(output);
            let err = is_tool_error(*status, output);
            let title = input
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(name.as_str())
                .to_owned();
            let sid = ctx.session_id.to_owned();
            let cid = call_id.clone();
            let tname = name.clone();
            let open_title = title.clone();
            let open_btn = button_with(
                cx,
                vec![
                    icons::panel_right(12.0, t.foreground),
                    text("Open in pane").font(text_xs_medium()).color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("view-card/generic/open/{call_id}"))
                    .has_svg(true),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                let props = json!({ "tool": tname, "callId": cid });
                let _ = crate::panes::open_tile(
                    s,
                    TileKind::View,
                    sid.clone(),
                    Some(format!("view:{cid}")),
                    open_title.clone(),
                    props,
                    Some(DropEdge::Right),
                    tx,
                );
            });
            show_card_shell(
                format!("view-card/generic/{call_id}"),
                &t,
                icons::app_window(15.0, t.fg_secondary),
                title,
                vec![live_badge(&t, *status == ToolStatus::Running, "Done")],
                Some(name.clone()),
                vec![open_btn],
                if err { out_text } else { None },
                None,
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Public frozen seam 2: `view_job_log` (TerminalViewer ANSI stream)
// ---------------------------------------------------------------------------

/// Build a theme-accurate 16-color `AnsiPalette` mapped directly from `Tok::ansi_*` tokens.
fn theuth_ansi_palette(t: &Tok, kit: &rune_kit::Kit) -> AnsiPalette {
    AnsiPalette::from_kit(kit)
        .with_colors([
            t.ansi_black,
            t.ansi_red,
            t.ansi_green,
            t.ansi_yellow,
            t.ansi_blue,
            t.ansi_magenta,
            t.ansi_cyan,
            t.ansi_white,
            t.ansi_bright_black,
            t.ansi_bright_red,
            t.ansi_bright_green,
            t.ansi_bright_yellow,
            t.ansi_bright_blue,
            t.ansi_bright_magenta,
            t.ansi_bright_cyan,
            t.ansi_bright_white,
        ])
        .with_default_fg(t.fg_primary)
        .with_default_bg(t.bg_layer_1)
}

/// Renders a read-only ANSI output stream (`TerminalViewer` / job log) using
/// `rune_kit::ansi_log::AnsiLogView` with `theme_kit::kit(cx)`, preserving all SGR
/// escape sequences (never stripping ANSI colours into plain text).
///
/// Includes a compact toolbar with live/finished status indicator, line count,
/// follow-tail toggle (`stick_bottom`), line-wrap toggle (`wrap`), and copy-log button.
pub fn view_job_log(
    s: &State,
    cx: &mut Cx<State>,
    key: &str,
    ansi_text: &str,
    running: bool,
) -> El {
    let t = tok(cx);
    let kit = theme_kit::kit(cx);
    let palette = theuth_ansi_palette(&t, &kit);

    let log = AnsiLog::parse(ansi_text);
    let line_count = log.line_count();

    // Follow defaults to `running`, toggleable by storing an explicit override in `s.ui`.
    let follow_override_key = format!("job-log/follow-toggle/{key}");
    let follow = if s.ui.is_open(&follow_override_key) {
        !running
    } else {
        running
    };

    // Line wrap defaults to `true`, toggleable via `s.ui`.
    let wrap_off_key = format!("job-log/wrap-off/{key}");
    let wrap = !s.ui.is_open(&wrap_off_key);

    let copied_key = format!("job-log/copied/{key}");
    let copied = s.ui.is_open(&copied_key);

    let fk = follow_override_key.clone();
    let follow_btn = button_with(
        cx,
        vec![
            icons::arrow_down_to_line(11.0, if follow { t.fg_accent } else { t.fg_secondary }),
            text("Follow")
                .font(text_11(500.0))
                .color(if follow { t.fg_accent } else { t.fg_secondary }),
        ],
        ButtonProps::new(
            if follow {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            },
            ButtonSize::Xs,
        )
        .key(format!("job-log/follow/{key}"))
        .has_svg(true),
    )
    .help(if follow {
        "Following output tail (click to pause)"
    } else {
        "Follow output tail"
    })
    .on_press(move |s: &mut State, tx: &mut Tx| {
        s.ui.toggle(fk.clone());
        tx.instant();
    });

    let wk = wrap_off_key.clone();
    let wrap_btn = button_with(
        cx,
        vec![
            icons::logs(11.0, if wrap { t.fg_accent } else { t.fg_secondary }),
            text("Wrap")
                .font(text_11(500.0))
                .color(if wrap { t.fg_accent } else { t.fg_secondary }),
        ],
        ButtonProps::new(
            if wrap {
                ButtonVariant::Secondary
            } else {
                ButtonVariant::Ghost
            },
            ButtonSize::Xs,
        )
        .key(format!("job-log/wrap/{key}"))
        .has_svg(true),
    )
    .help(if wrap {
        "Disable line wrapping"
    } else {
        "Enable line wrapping"
    })
    .on_press(move |s: &mut State, tx: &mut Tx| {
        s.ui.toggle(wk.clone());
        tx.instant();
    });

    let plain_copy = log.plain_text();
    let ck = copied_key.clone();
    let copy_btn = button_with(
        cx,
        vec![
            if copied {
                icons::check(11.0, t.status_success_fg)
            } else {
                icons::copy(11.0, t.fg_secondary)
            },
            text(if copied { "Copied" } else { "Copy" })
                .font(text_11(500.0))
                .color(if copied {
                    t.status_success_fg
                } else {
                    t.fg_secondary
                }),
        ],
        ButtonProps::new(ButtonVariant::Ghost, ButtonSize::Xs)
            .key(format!("job-log/copy/{key}"))
            .has_svg(true),
    )
    .help("Copy decoded log output to clipboard")
    .on_press(move |s: &mut State, tx: &mut Tx| {
        tx.copy(plain_copy.clone());
        s.ui.set_open(ck.clone(), true);
        tx.instant();
    });

    let toolbar = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(10.0)
        .py(5.0)
        .fill(t.bg_layer_2.alpha(0.55))
        .child(
            row()
                .items_center()
                .gap(8.0)
                .child(live_badge(&t, running, "Finished"))
                .child(
                    text(format!(
                        "{line_count} {}",
                        if line_count == 1 { "line" } else { "lines" }
                    ))
                    .font(text_11_mono(400.0))
                    .color(t.fg_tertiary),
                ),
        )
        .child(
            row()
                .items_center()
                .gap(4.0)
                .child(follow_btn)
                .child(wrap_btn)
                .child(copy_btn),
        );

    let body = if log.is_empty() {
        el().w_full()
            .px(12.0)
            .py(14.0)
            .child(
                text(if running {
                    "Waiting for output…"
                } else {
                    "No output."
                })
                .font(text_12_mono(400.0))
                .color(t.fg_tertiary),
            )
    } else {
        AnsiLogView::new(&log)
            .style(text_12_mono(400.0))
            .palette(palette)
            .wrap(wrap)
            .stick_bottom(follow)
            .selectable(true)
            .scroll_bar()
            .pad_x(12.0)
            .pad_y(8.0)
            .max_height(384.0)
            .label(format!("Job output log ({key})"))
            .build(&kit)
    };

    col()
        .key(format!("job-log/{key}"))
        .w_full()
        .min_w(0.0)
        .radius(10.0)
        .clip_soft(0.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(toolbar)
        .child(el().w_full().h(1.0).fill(t.border_subtle))
        .child(body)
}
