//! Port of `crates/desktop/ui/src/components/chat/McpAppFrame.tsx` (`McpAppCard` & `McpAppFrame`).
//!
//! Renders SEP-1865 MCP App cards and interactive app frames inside the session transcript:
//! - Slim header bar: server badge (mono 11px), Q1 network/domain badge (`Offline`, `Offline (N blocked)`,
//!   `<host>`, `N domains`) with expandable declared-domains drawer, lifecycle status pill, error counter
//!   toggle, refresh (`McpAppGetView` / `AppCallStatus`), open-in-pane trigger (`crate::panes::open_tile`),
//!   fullscreen expand/collapse (`Escape` closes), and close (`AppClose`).
//! - Structured tool action controls (`AppCallTool` / `McpAppCallTool`) for declared app actions/queries.
//! - Status & structured result body, HTML view summary / heavy-page gate (`Load view`), unavailable fallback.
//!
//! Decoupling invariant: never imports `trellis` directly; opens panes via `crate::panes::open_tile`.

use rune::{
    Color, Cursor, Cx, El, EscapeBand, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, row,
    text,
};
use serde_json::{Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, font, tok};
use crate::ui::{
    BadgeVariant, ButtonProps, ButtonSize, ButtonVariant, OVERLAY_MODALS, badge, button_with,
    text_xs, text_xs_medium,
};
use crate::wire::{methods, types};

/// Structured metadata extracted from `EntryKind::Tool` (`meta`, `input`, `output`).
struct McpAppMeta {
    call_id: String,
    tool_name: String,
    server: String,
    instance_id: String,
    resource_uri: Option<String>,
    prefers_border: bool,
    unavailable_reason: Option<String>,
    strict_offline: bool,
    declared_domains: Vec<String>,
    csp_domains_count: u32,
    heavy_gate: bool,
    actions: Vec<McpAppAction>,
    output_text: Option<String>,
    structured: Option<Value>,
    is_error: bool,
}

#[derive(Clone, Debug)]
struct McpAppAction {
    id: String,
    label: String,
    statement_id: String,
    remote_tool: Option<String>,
    args: Value,
}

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
            if let Some(s) = map.get("content").and_then(Value::as_str) {
                return Some(s.to_owned());
            }
            serde_json::to_string_pretty(val).ok()
        }
        other => serde_json::to_string_pretty(other).ok(),
    }
}

fn extract_string_list(val: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(arr)) = val else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn extract_actions(meta_obj: Option<&serde_json::Map<String, Value>>, input: &Value, output: &Option<Value>) -> Vec<McpAppAction> {
    let mut out = Vec::new();
    let sources = [
        meta_obj.and_then(|m| m.get("actions")),
        meta_obj.and_then(|m| m.get("tools")),
        input.get("actions"),
        output.as_ref().and_then(|o| o.get("actions")),
    ];
    for src in sources.into_iter().flatten() {
        let Some(arr) = src.as_array() else { continue };
        for (idx, item) in arr.iter().enumerate() {
            let Some(obj) = item.as_object() else { continue };
            let id = obj
                .get("id")
                .or_else(|| obj.get("action_id"))
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("action_{idx}"));
            let label = obj
                .get("label")
                .or_else(|| obj.get("title"))
                .or_else(|| obj.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let statement_id = obj
                .get("statement_id")
                .or_else(|| obj.get("statementId"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_owned();
            let remote_tool = obj
                .get("tool")
                .or_else(|| obj.get("remote_tool"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let args = obj.get("args").cloned().unwrap_or_else(|| json!({}));
            out.push(McpAppAction {
                id,
                label,
                statement_id,
                remote_tool,
                args,
            });
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

fn parse_mcp_app_meta(entry: &Entry) -> Option<McpAppMeta> {
    let EntryKind::Tool {
        call_id,
        name,
        input,
        output,
        status,
        meta,
        ..
    } = &entry.kind
    else {
        return None;
    };

    let app_obj = meta
        .get("mcp_app")
        .or_else(|| meta.get("mcpApp"))
        .or_else(|| meta.get("app"))
        .and_then(Value::as_object)
        .or_else(|| meta.as_object());

    let server = app_obj
        .and_then(|m| m.get("server"))
        .and_then(Value::as_str)
        .or_else(|| input.get("server").and_then(Value::as_str))
        .unwrap_or_else(|| name.split("__").next().unwrap_or(name.as_str()))
        .to_owned();

    let instance_id = app_obj
        .and_then(|m| m.get("instance_id").or_else(|| m.get("instanceId")))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("inst:{call_id}"));

    let resource_uri = app_obj
        .and_then(|m| m.get("resource_uri").or_else(|| m.get("resourceUri")))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let prefers_border = app_obj
        .and_then(|m| m.get("prefers_border").or_else(|| m.get("prefersBorder")))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let unavailable_reason = app_obj
        .and_then(|m| m.get("unavailable_reason").or_else(|| m.get("unavailableReason")))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned);

    let strict_offline = app_obj
        .and_then(|m| m.get("strict_offline").or_else(|| m.get("strictOffline")))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut declared_domains = extract_string_list(
        app_obj.and_then(|m| m.get("declared_domains").or_else(|| m.get("declaredDomains"))),
    );
    let csp_domains_count = app_obj
        .and_then(|m| m.get("csp_domains_count").or_else(|| m.get("cspDomainsCount")))
        .and_then(Value::as_u64)
        .map(|n| n as u32)
        .unwrap_or(declared_domains.len() as u32);
    if declared_domains.is_empty() && csp_domains_count > 0 {
        // Placeholder entries if only the count was provided in EntryKind::Tool::meta before McpAppGetView loads.
        declared_domains.reserve(csp_domains_count as usize);
    }

    let heavy_gate = app_obj
        .and_then(|m| m.get("heavy_gate").or_else(|| m.get("heavyGate")))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let actions = extract_actions(app_obj, input, output);
    let output_text = extract_output_text(output);
    let structured = output
        .as_ref()
        .and_then(|o| o.get("structured").or_else(|| o.get("structuredContent")).cloned())
        .or_else(|| {
            output.as_ref().and_then(|o| {
                if o.is_object() {
                    Some(o.clone())
                } else {
                    None
                }
            })
        });

    let is_error = *status == ToolStatus::Error
        || output
            .as_ref()
            .and_then(|o| o.get("isError").or_else(|| o.get("is_error")))
            .and_then(Value::as_bool)
            .unwrap_or(false);

    Some(McpAppMeta {
        call_id: call_id.clone(),
        tool_name: name.clone(),
        server,
        instance_id,
        resource_uri,
        prefers_border,
        unavailable_reason,
        strict_offline,
        declared_domains,
        csp_domains_count,
        heavy_gate,
        actions,
        output_text,
        structured,
        is_error,
    })
}

/// Format an origin URL as its hostname for the Q1 domain badge (`McpAppFrame.tsx:formatOriginHost`).
fn format_origin_host(origin: &str) -> String {
    let stripped = origin
        .trim()
        .strip_prefix("https://")
        .or_else(|| origin.trim().strip_prefix("http://"))
        .or_else(|| origin.trim().strip_prefix("wss://"))
        .or_else(|| origin.trim().strip_prefix("ws://"))
        .unwrap_or(origin.trim());
    stripped
        .split('/')
        .next()
        .unwrap_or(stripped)
        .to_owned()
}

fn compact_json_preview(val: &Value, max_chars: usize) -> String {
    let raw = serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string());
    if raw.len() <= max_chars {
        raw
    } else {
        let mut end = max_chars;
        while !raw.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        format!("{}…", &raw[..end])
    }
}

fn extract_html_summary(html: &str) -> String {
    // Extract <title> if present, otherwise return a compact stripped text excerpt.
    let lower = html.to_ascii_lowercase();
    if let (Some(start), Some(end)) = (lower.find("<title>"), lower.find("</title>")) {
        let title_start = start + 7;
        if title_start < end && end <= html.len() {
            let title = html[title_start..end].trim();
            if !title.is_empty() {
                return title.to_owned();
            }
        }
    }
    let mut out = String::new();
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !out.ends_with(' ') && !out.is_empty() {
                    out.push(' ');
                }
            }
            c if !in_tag => {
                if c.is_whitespace() {
                    if !out.ends_with(' ') && !out.is_empty() {
                        out.push(' ');
                    }
                } else {
                    out.push(c);
                }
            }
            _ => {}
        }
        if out.len() >= 220 {
            out.push('…');
            break;
        }
    }
    out.trim().to_owned()
}

fn small_header_icon_btn(
    key: String,
    icon: El,
    tooltip: &str,
    t: &Tok,
    on_press: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .w(24.0)
        .h(24.0)
        .radius(6.0)
        .center()
        .cursor(Cursor::Pointer)
        .hover_fill(t.bg_layer_2)
        .press_fill(t.bg_layer_3)
        .help(tooltip)
        .press_on_return()
        .on_press(on_press)
        .child(icon)
}

fn status_badge_el(
    cx: &Cx<State>,
    t: &Tok,
    status: ToolStatus,
    closed: bool,
    loading: bool,
    call_status: Option<&str>,
) -> El {
    let (label, bg, border, fg) = if closed {
        ("Closed", t.bg_layer_2, t.border_subtle, t.fg_tertiary)
    } else if loading || status == ToolStatus::Running || call_status == Some("running") {
        ("Running", t.status_info_bg, t.status_info_border, t.status_info_fg)
    } else if status == ToolStatus::Error
        || call_status == Some("failed")
        || call_status == Some("unavailable")
    {
        ("Error", t.status_danger_bg, t.status_danger_border, t.status_danger_fg)
    } else if call_status == Some("needs_approval") {
        ("Needs approval", t.status_warning_bg, t.status_warning_border, t.status_warning_fg)
    } else if status == ToolStatus::Interrupted {
        ("Interrupted", t.status_warning_bg, t.status_warning_border, t.status_warning_fg)
    } else {
        ("Ready", t.status_success_bg, t.status_success_border, t.status_success_fg)
    };

    let _ = cx;
    row()
        .items_center()
        .gap(4.0)
        .px(7.0)
        .py(2.0)
        .radius(999.0)
        .fill(bg)
        .border(1.0, border)
        .child(text(label).font(text_11(500.0)).color(fg))
}

fn render_domain_badge(
    t: &Tok,
    domains_key: String,
    strict_offline: bool,
    declared_domains: &[String],
    declared_count: usize,
    domains_open: bool,
) -> El {
    let (icon, label, fg, bg, border, tip) = if strict_offline && declared_count > 0 {
        (
            icons::shield_off(12.0, t.status_warning_fg),
            format!("Offline ({declared_count} blocked)"),
            t.status_warning_fg,
            t.status_warning_bg,
            t.status_warning_border,
            "Strict offline mode blocked external domains declared by this view".to_owned(),
        )
    } else if declared_count == 0 {
        (
            icons::shield(12.0, t.fg_tertiary),
            "Offline".to_owned(),
            t.fg_tertiary,
            t.bg_layer_2.alpha(0.5),
            t.border_subtle,
            "Sandboxed offline view — no external domains declared".to_owned(),
        )
    } else if declared_count == 1 {
        let host = declared_domains
            .first()
            .map(|d| format_origin_host(d))
            .unwrap_or_else(|| "1 domain".to_owned());
        (
            icons::globe(12.0, t.fg_secondary),
            host.clone(),
            t.fg_secondary,
            t.bg_layer_2.alpha(0.6),
            t.border_subtle,
            format!("View may connect to {host}"),
        )
    } else {
        (
            icons::globe(12.0, t.fg_secondary),
            format!("{declared_count} domains"),
            t.fg_secondary,
            t.bg_layer_2.alpha(0.6),
            t.border_subtle,
            format!("View declared {declared_count} external domains — click to inspect"),
        )
    };

    let clickable = declared_count > 0;
    let mut pill = row()
        .key(format!("{domains_key}/badge"))
        .items_center()
        .gap(4.0)
        .px(6.0)
        .py(2.0)
        .radius(6.0)
        .fill(if domains_open { t.bg_layer_2 } else { bg })
        .border(1.0, border)
        .help(tip)
        .child(icon)
        .child(text(label).font(text_11(500.0)).color(fg));

    if clickable {
        pill = pill
            .cursor(Cursor::Pointer)
            .hover_fill(t.bg_layer_2)
            .press_on_return()
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.toggle(domains_key.clone());
                tx.instant();
            });
    }
    pill
}

fn dispatch_refresh(
    s: &mut State,
    session_id: String,
    call_id: String,
    req_id: Option<String>,
    loading_key: String,
    view_key: String,
    result_key: String,
    error_key: String,
    tx: &mut Tx,
) {
    s.ui.set_open(loading_key.clone(), true);
    s.ui.clear_highlighted(&error_key);
    tx.instant();

    // If an app_call_tool request_id is tracked, poll `AppCallStatus` as well.
    if let Some(rid) = req_id {
        let rk = result_key.clone();
        let ek = error_key.clone();
        s.rpc
            .call::<methods::AppCallStatus>((rid,), move |s, res, tx| {
                match res {
                    Ok(app_res) => {
                        if let Ok(json_str) = serde_json::to_string(&app_res) {
                            s.ui.set_highlighted(rk, json_str);
                        }
                    }
                    Err(e) => {
                        s.ui.set_highlighted(ek, e.to_string());
                    }
                }
                tx.instant();
            });
    }

    // Fetch the SEP-1865 view via `McpAppGetView`.
    let lk = loading_key;
    let vk = view_key;
    let ek = error_key;
    s.rpc.call::<methods::McpAppGetView>(
        (session_id, call_id),
        move |s, res, tx| {
            s.ui.set_open(lk, false);
            match res {
                Ok(view) => {
                    if let Ok(json_str) = serde_json::to_string(&view) {
                        s.ui.set_highlighted(vk, json_str);
                    }
                    s.ui.clear_highlighted(&ek);
                }
                Err(e) => {
                    s.ui.set_highlighted(ek, e.to_string());
                }
            }
            tx.instant();
        },
    );
}

fn render_frame_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    meta: &McpAppMeta,
    status: ToolStatus,
    in_fullscreen: bool,
) -> El {
    let t = tok(cx);
    let call_id = meta.call_id.clone();
    let session_id = ctx.session_id.to_owned();

    let domains_key = format!("mcp-app/domains/{call_id}");
    let errors_key = format!("mcp-app/errors/{call_id}");
    let fullscreen_key = format!("mcp-app/fullscreen/{call_id}");
    let loaded_key = format!("mcp-app/loaded/{call_id}");
    let closed_key = format!("mcp-app/closed/{call_id}");
    let loading_key = format!("mcp-app/loading/{call_id}");
    let view_key = format!("mcp-app/view/{call_id}");
    let result_key = format!("mcp-app/call-result/{call_id}");
    let error_key = format!("mcp-app/error/{call_id}");
    let req_id_key = format!("mcp-app/req-id/{call_id}");

    let domains_open = s.ui.is_open(&domains_key);
    let errors_open = s.ui.is_open(&errors_key);
    let loaded = s.ui.is_open(&loaded_key);
    let closed = s.ui.is_open(&closed_key);
    let loading = s.ui.is_open(&loading_key);

    let fetched_view: Option<types::McpAppView> = s
        .ui
        .highlighted(&view_key)
        .and_then(|raw| serde_json::from_str(raw).ok());

    let last_app_result: Option<types::AppToolResult> = s
        .ui
        .highlighted(&result_key)
        .and_then(|raw| serde_json::from_str(raw).ok());

    let last_mcp_result: Option<types::McpAppToolCallResult> = if last_app_result.is_none() {
        s.ui.highlighted(&result_key)
            .and_then(|raw| serde_json::from_str(raw).ok())
    } else {
        None
    };

    let rpc_error = s.ui.highlighted(&error_key).map(str::to_owned);

    // Effective view domains & strict-offline flag (prefer fetched view over initial meta).
    let effective_domains: Vec<String> = fetched_view
        .as_ref()
        .map(|v| v.declared_domains.clone())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| meta.declared_domains.clone());
    let declared_count = effective_domains
        .len()
        .max(meta.csp_domains_count as usize);
    let strict_offline = fetched_view
        .as_ref()
        .map(|v| v.strict_offline)
        .unwrap_or(meta.strict_offline);

    // Collect runtime/RPC errors for the error drawer toggle.
    let mut errors: Vec<String> = Vec::new();
    if let Some(err) = &rpc_error {
        errors.push(err.clone());
    }
    if let Some(res) = &last_app_result {
        if res.is_error && !res.content.is_empty() {
            errors.push(res.content.clone());
        }
    }
    if let Some(res) = &last_mcp_result {
        if res.is_error {
            errors.push(compact_json_preview(&res.content, 240));
        }
    }
    if meta.is_error {
        if let Some(txt) = &meta.output_text {
            if !txt.trim().is_empty() {
                errors.push(txt.clone());
            }
        }
    }

    let call_status_str = last_app_result.as_ref().map(|r| match r.status {
        types::CallStatus::Running => "running",
        types::CallStatus::Succeeded => "succeeded",
        types::CallStatus::Failed => "failed",
        types::CallStatus::Unknown => "unknown",
        types::CallStatus::NeedsApproval => "needs_approval",
        types::CallStatus::Unavailable => "unavailable",
        types::CallStatus::Busy => "running",
        types::CallStatus::Cancelled => "cancelled",
    });

    // Header bar (slim: bg-layer-1, border-b border-border-subtle, px-3 py-1.5)
    let mut header_left = row()
        .items_center()
        .gap(8.0)
        .min_w(0.0)
        .grow(1.0)
        .child(icons::app_window(14.0, t.fg_secondary))
        .child(
            text(meta.server.clone())
                .font(text_11_mono(500.0))
                .color(t.fg_secondary)
                .truncate(),
        )
        .child(status_badge_el(
            cx,
            &t,
            status,
            closed,
            loading,
            call_status_str,
        ))
        .child(render_domain_badge(
            &t,
            domains_key.clone(),
            strict_offline,
            &effective_domains,
            declared_count,
            domains_open,
        ));

    if let Some(uri) = &meta.resource_uri {
        header_left = header_left.child(
            text(uri.clone())
                .font(text_11_mono(400.0))
                .color(t.fg_tertiary)
                .truncate()
                .min_w(0.0),
        );
    }

    let mut header_right = row().items_center().gap(4.0).shrink();

    if !errors.is_empty() {
        let ek = errors_key.clone();
        let err_count = errors.len();
        header_right = header_right.child(
            row()
                .key(format!("mcp-app/err-btn/{call_id}"))
                .items_center()
                .gap(4.0)
                .px(6.0)
                .py(2.0)
                .radius(6.0)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .cursor(Cursor::Pointer)
                .hover_fill(t.status_danger_bg)
                .press_on_return()
                .on_press(move |s: &mut State, tx: &mut Tx| {
                    s.ui.toggle(ek.clone());
                    tx.instant();
                })
                .child(icons::triangle_alert(11.0, t.status_danger_fg))
                .child(
                    text(if err_count == 1 {
                        "1 error".to_owned()
                    } else {
                        format!("{err_count} errors")
                    })
                    .font(text_11(500.0))
                    .color(t.status_danger_fg),
                ),
        );
    }

    // Refresh button (calls AppCallStatus if active request + McpAppGetView)
    {
        let sid = session_id.clone();
        let cid = call_id.clone();
        let lk = loading_key.clone();
        let vk = view_key.clone();
        let rk = result_key.clone();
        let ek = error_key.clone();
        let rid_k = req_id_key.clone();
        header_right = header_right.child(small_header_icon_btn(
            format!("mcp-app/refresh/{call_id}"),
            icons::refresh_cw(13.0, t.fg_secondary),
            "Refresh app view & call status",
            &t,
            move |s, tx| {
                let req_id = s.ui.highlighted(&rid_k).map(str::to_owned);
                dispatch_refresh(
                    s,
                    sid.clone(),
                    cid.clone(),
                    req_id,
                    lk.clone(),
                    vk.clone(),
                    rk.clone(),
                    ek.clone(),
                    tx,
                );
            },
        ));
    }

    // Open in pane trigger (`crate::panes::open_tile`)
    {
        let sid = session_id.clone();
        let cid = call_id.clone();
        let title = format!("App · {}", meta.server);
        let uri = meta.resource_uri.clone();
        let server = meta.server.clone();
        header_right = header_right.child(small_header_icon_btn(
            format!("mcp-app/open-tile/{call_id}"),
            icons::panel_right(13.0, t.fg_secondary),
            "Open app in pane",
            &t,
            move |s, tx| {
                let props = json!({
                    "kind": "mcpApp",
                    "sessionId": sid,
                    "callId": cid,
                    "server": server,
                    "resourceUri": uri,
                });
                let _ = crate::panes::open_tile(
                    s,
                    TileKind::View,
                    sid.clone(),
                    Some(format!("mcp-app:{cid}")),
                    title.clone(),
                    props,
                    Some(DropEdge::Right),
                    tx,
                );
            },
        ));
    }

    // Fullscreen expand / collapse button
    {
        let fk = fullscreen_key.clone();
        header_right = header_right.child(small_header_icon_btn(
            format!("mcp-app/fs/{call_id}/{}", if in_fullscreen { "min" } else { "max" }),
            if in_fullscreen {
                icons::minimize_2(13.0, t.fg_secondary)
            } else {
                icons::maximize_2(13.0, t.fg_secondary)
            },
            if in_fullscreen {
                "Exit fullscreen (Esc)"
            } else {
                "Expand fullscreen"
            },
            &t,
            move |s, tx| {
                s.ui.toggle(fk.clone());
                tx.instant();
            },
        ));
    }

    // Close app instance button (`AppClose`)
    if !ctx.read_only && !closed {
        let inst = meta.instance_id.clone();
        let ck = closed_key.clone();
        let fk = fullscreen_key.clone();
        let ek = error_key.clone();
        header_right = header_right.child(small_header_icon_btn(
            format!("mcp-app/close/{call_id}"),
            icons::x(13.0, t.fg_secondary),
            "Close app instance",
            &t,
            move |s, tx| {
                s.ui.set_open(ck.clone(), true);
                s.ui.set_open(fk.clone(), false);
                let ek2 = ek.clone();
                s.rpc.call::<methods::AppClose>((inst.clone(),), move |s, res, tx| {
                    if let Err(e) = res {
                        s.ui.set_highlighted(ek2, e.to_string());
                    }
                    tx.instant();
                });
                tx.instant();
            },
        ));
    }

    let header = row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(8.0)
        .px(12.0)
        .py(6.0)
        .fill(t.bg_layer_1)
        .child(header_left)
        .child(header_right);

    let mut card = col()
        .w_full()
        .min_w(0.0)
        .radius(if in_fullscreen { 12.0 } else { 12.0 })
        .clip_soft(0.0)
        .fill(t.background)
        .border(
            1.0,
            if meta.prefers_border {
                t.border_subtle
            } else {
                t.border_subtle.alpha(0.5)
            },
        )
        .child(header)
        .child(el().w_full().h(1.0).fill(t.border_subtle));

    // Expandable declared-domains drawer
    if domains_open && declared_count > 0 {
        let mut drawer = col()
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(4.0)
            .fill(t.bg_layer_1)
            .child(
                text(if strict_offline {
                    "Declared external domains (blocked by strict offline mode):"
                } else {
                    "Declared external CSP domains:"
                })
                .font(text_11(500.0))
                .color(if strict_offline {
                    t.status_warning_fg
                } else {
                    t.fg_secondary
                })
                .w_full()
                .wrap(),
            );
        let mut chips = row().w_full().flex_wrap().gap(4.0);
        if effective_domains.is_empty() {
            chips = chips.child(
                text(format!(
                    "{declared_count} domain(s) declared — click Refresh to inspect manifest"
                ))
                .font(text_11(400.0))
                .color(t.fg_tertiary),
            );
        } else {
            for dom in &effective_domains {
                chips = chips.child(
                    el().px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .fill(t.bg_layer_2)
                        .child(text(dom.clone()).font(text_11_mono(400.0)).color(t.fg_primary)),
                );
            }
        }
        drawer = drawer.child(chips);
        card = card
            .child(drawer)
            .child(el().w_full().h(1.0).fill(t.border_subtle));
    }

    // Expandable error log drawer
    if errors_open && !errors.is_empty() {
        let mut err_box = col()
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(4.0)
            .fill(t.status_danger_bg);
        for msg in &errors {
            err_box = err_box.child(
                text(msg.clone())
                    .font(text_12_mono(400.0))
                    .color(t.status_danger_fg)
                    .w_full()
                    .wrap()
                    .selectable(true),
            );
        }
        card = card
            .child(err_box)
            .child(el().w_full().h(1.0).fill(t.status_danger_border.alpha(0.4)));
    }

    // Main body
    if closed {
        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .px(14.0)
                .py(12.0)
                .child(
                    text("App instance closed.")
                        .font(text_xs())
                        .color(t.fg_tertiary),
                )
                .child({
                    let ck = closed_key.clone();
                    button_with(
                        cx,
                        "Reopen",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("mcp-app/reopen/{call_id}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.set_open(ck.clone(), false);
                        tx.instant();
                    })
                }),
        );
        return card;
    }

    // Heavy-page gate (McpAppFrame.tsx: "This interactive view is large — Load view")
    if meta.heavy_gate && !loaded && fetched_view.is_none() {
        let lk_gate = loaded_key.clone();
        let sid = session_id.clone();
        let cid = call_id.clone();
        let lk = loading_key.clone();
        let vk = view_key.clone();
        let rk = result_key.clone();
        let ek = error_key.clone();
        card = card.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(12.0)
                .px(14.0)
                .py(12.0)
                .child(
                    col()
                        .gap(2.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            text("Interactive app view paused")
                                .font(text_xs_medium())
                                .color(t.fg_primary),
                        )
                        .child(
                            text("Click Load view to fetch and render this MCP app.")
                                .font(text_11(400.0))
                                .color(t.fg_secondary)
                                .w_full()
                                .wrap(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Load view",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("mcp-app/load-view/{call_id}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.set_open(lk_gate.clone(), true);
                        dispatch_refresh(
                            s,
                            sid.clone(),
                            cid.clone(),
                            None,
                            lk.clone(),
                            vk.clone(),
                            rk.clone(),
                            ek.clone(),
                            tx,
                        );
                    }),
                ),
        );
        return card;
    }

    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(12.0)
        .gap(10.0);

    // Structured tool action controls (`AppCallTool` / `McpAppCallTool`)
    if !meta.actions.is_empty() && !ctx.read_only {
        let mut actions_row = row().w_full().flex_wrap().items_center().gap(6.0);
        for action in &meta.actions {
            let sid = session_id.clone();
            let cid = call_id.clone();
            let inst = meta.instance_id.clone();
            let act = action.clone();
            let lk = loading_key.clone();
            let rk = result_key.clone();
            let ek = error_key.clone();
            let rid_k = req_id_key.clone();
            let btn = button_with(
                cx,
                vec![
                    icons::play(11.0, t.foreground),
                    text(action.label.clone()).font(text_xs_medium()).color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("mcp-app/action/{call_id}/{}", action.id))
                    .has_svg(true)
                    .disabled(loading),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_open(lk.clone(), true);
                s.ui.clear_highlighted(&ek);
                let req_id = format!("req-{}-{}", cid, tx.unix_ms());
                s.ui.set_highlighted(rid_k.clone(), req_id.clone());

                if let Some(remote_tool) = act.remote_tool.clone() {
                    let lk2 = lk.clone();
                    let rk2 = rk.clone();
                    let ek2 = ek.clone();
                    s.rpc.call::<methods::McpAppCallTool>(
                        (sid.clone(), cid.clone(), remote_tool, act.args.clone()),
                        move |s, res, tx| {
                            s.ui.set_open(lk2, false);
                            match res {
                                Ok(out) => {
                                    if let Ok(json_str) = serde_json::to_string(&out) {
                                        s.ui.set_highlighted(rk2, json_str);
                                    }
                                }
                                Err(e) => {
                                    s.ui.set_highlighted(ek2, e.to_string());
                                }
                            }
                            tx.instant();
                        },
                    );
                } else {
                    let call_args = types::CallArgs {
                        action_id: Some(act.id.clone()),
                        args: act.args.clone(),
                        generation: 1,
                        instance_id: inst.clone(),
                        record_call_id: cid.clone(),
                        request_id: req_id,
                        statement_id: act.statement_id.clone(),
                        trigger: types::Trigger::Press,
                    };
                    let lk2 = lk.clone();
                    let rk2 = rk.clone();
                    let ek2 = ek.clone();
                    s.rpc.call::<methods::AppCallTool>((call_args,), move |s, res, tx| {
                        s.ui.set_open(lk2, false);
                        match res {
                            Ok(out) => {
                                if let Ok(json_str) = serde_json::to_string(&out) {
                                    s.ui.set_highlighted(rk2, json_str);
                                }
                            }
                            Err(e) => {
                                s.ui.set_highlighted(ek2, e.to_string());
                            }
                        }
                        tx.instant();
                    });
                }
                tx.instant();
            });
            actions_row = actions_row.child(btn);
        }
        body = body.child(actions_row);
    }

    // Status / result body: fetched view summary, latest call result, or initial tool output
    if loading {
        body = body.child(
            row()
                .items_center()
                .gap(6.0)
                .child(icons::loader_2(13.0, t.fg_secondary))
                .child(
                    text("Loading MCP app view…")
                        .font(text_xs())
                        .color(t.fg_secondary),
                ),
        );
    }

    if let Some(view) = &fetched_view {
        let html_summary = extract_html_summary(&view.html);
        if !html_summary.is_empty() {
            body = body.child(
                col()
                    .w_full()
                    .px(10.0)
                    .py(8.0)
                    .gap(4.0)
                    .radius(8.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .child(
                        row()
                            .items_center()
                            .justify_between()
                            .gap(6.0)
                            .child(
                                text("Interactive view snapshot")
                                    .font(text_11(500.0))
                                    .color(t.fg_secondary),
                            )
                            .child(
                                text(format!("{} bytes HTML", view.html.len()))
                                    .font(text_11_mono(400.0))
                                    .color(t.fg_tertiary),
                            ),
                    )
                    .child(
                        text(html_summary)
                            .font(text_xs())
                            .color(t.fg_primary)
                            .w_full()
                            .wrap()
                            .selectable(true),
                    ),
            );
        }
        if !view.content.is_null() {
            body = body.child(
                col()
                    .w_full()
                    .max_h(if in_fullscreen { 480.0 } else { 220.0 })
                    .px(10.0)
                    .py(8.0)
                    .radius(8.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text(compact_json_preview(&view.content, 2400))
                            .font(text_12_mono(400.0))
                            .color(t.fg_primary)
                            .w_full()
                            .wrap()
                            .selectable(true),
                    ),
            );
        }
    } else if let Some(res) = &last_app_result {
        let body_text = if !res.content.is_empty() {
            res.content.clone()
        } else if !res.structured.is_null() {
            compact_json_preview(&res.structured, 2000)
        } else {
            format!("Action status: {:?}", res.status)
        };
        body = body.child(
            col()
                .w_full()
                .max_h(if in_fullscreen { 480.0 } else { 220.0 })
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(if res.is_error {
                    t.status_danger_bg
                } else {
                    t.bg_layer_1
                })
                .border(
                    1.0,
                    if res.is_error {
                        t.status_danger_border
                    } else {
                        t.border_subtle
                    },
                )
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text(body_text)
                        .font(text_12_mono(400.0))
                        .color(if res.is_error {
                            t.status_danger_fg
                        } else {
                            t.fg_primary
                        })
                        .w_full()
                        .wrap()
                        .selectable(true),
                ),
        );
    } else if let Some(res) = &last_mcp_result {
        let preview = res
            .structured_content
            .as_ref()
            .map(|v| compact_json_preview(v, 2000))
            .unwrap_or_else(|| compact_json_preview(&res.content, 2000));
        body = body.child(
            col()
                .w_full()
                .max_h(if in_fullscreen { 480.0 } else { 220.0 })
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(if res.is_error {
                    t.status_danger_bg
                } else {
                    t.bg_layer_1
                })
                .border(
                    1.0,
                    if res.is_error {
                        t.status_danger_border
                    } else {
                        t.border_subtle
                    },
                )
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text(preview)
                        .font(text_12_mono(400.0))
                        .color(if res.is_error {
                            t.status_danger_fg
                        } else {
                            t.fg_primary
                        })
                        .w_full()
                        .wrap()
                        .selectable(true),
                ),
        );
    } else if let Some(structured) = &meta.structured {
        body = body.child(
            col()
                .w_full()
                .max_h(if in_fullscreen { 480.0 } else { 220.0 })
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text(compact_json_preview(structured, 2000))
                        .font(text_12_mono(400.0))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap()
                        .selectable(true),
                ),
        );
    } else if let Some(out_txt) = &meta.output_text {
        body = body.child(
            col()
                .w_full()
                .max_h(if in_fullscreen { 480.0 } else { 220.0 })
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.bg_layer_1)
                .border(1.0, t.border_subtle)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    text(out_txt.clone())
                        .font(text_12_mono(400.0))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap()
                        .selectable(true),
                ),
        );
    } else {
        let sid = session_id.clone();
        let cid = call_id.clone();
        let lk = loading_key.clone();
        let vk = view_key.clone();
        let rk = result_key.clone();
        let ek = error_key.clone();
        body = body.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    text(format!("MCP App `{}` ready — fetch interactive view or open in pane.", meta.tool_name))
                        .font(text_xs())
                        .color(t.fg_secondary)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                )
                .child(
                    button_with(
                        cx,
                        "Fetch view",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("mcp-app/fetch/{call_id}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        dispatch_refresh(
                            s,
                            sid.clone(),
                            cid.clone(),
                            None,
                            lk.clone(),
                            vk.clone(),
                            rk.clone(),
                            ek.clone(),
                            tx,
                        );
                    }),
                ),
        );
    }

    card = card.child(body);
    card
}

/// Renders an MCP App card (`McpAppCard` / `McpAppFrame`) for a tool entry in the transcript.
pub fn view(s: &State, cx: &mut Cx<State>, ctx: &CardCtx<'_>, entry: &Entry) -> El {
    let t = tok(cx);
    let Some(meta) = parse_mcp_app_meta(entry) else {
        return el().key(format!("mcp-app/empty/{}", entry.id));
    };

    let status = match &entry.kind {
        EntryKind::Tool { status, .. } => *status,
        _ => ToolStatus::Done,
    };

    // Unavailable fallback (`McpAppCard` when `unavailable_reason` is present)
    if let Some(reason) = &meta.unavailable_reason {
        let mut fallback = col()
            .key(format!("mcp-app/unavail/{}", meta.call_id))
            .w_full()
            .min_w(0.0)
            .my(8.0)
            .px(14.0)
            .py(10.0)
            .gap(6.0)
            .radius(12.0)
            .fill(t.background)
            .border(1.0, t.border_subtle)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .gap(8.0)
                    .child(icons::app_window(14.0, t.fg_tertiary))
                    .child(
                        text(meta.server.clone())
                            .font(text_11_mono(500.0))
                            .color(t.fg_secondary),
                    )
                    .child(badge(cx, "Interactive view unavailable", BadgeVariant::Outline)),
            )
            .child(
                text(reason.clone())
                    .font(text_xs())
                    .color(t.fg_secondary)
                    .w_full()
                    .wrap(),
            );

        if let Some(out_txt) = &meta.output_text {
            if !out_txt.trim().is_empty() {
                fallback = fallback.child(
                    col()
                        .w_full()
                        .max_h(180.0)
                        .px(10.0)
                        .py(8.0)
                        .radius(8.0)
                        .fill(t.bg_layer_1)
                        .border(1.0, t.border_subtle)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(
                            text(out_txt.clone())
                                .font(text_12_mono(400.0))
                                .color(t.fg_primary)
                                .w_full()
                                .wrap()
                                .selectable(true),
                        ),
                );
            }
        }
        return fallback;
    }

    let fullscreen_key = format!("mcp-app/fullscreen/{}", meta.call_id);
    let is_fullscreen = s.ui.is_open(&fullscreen_key);

    let inline_card = el()
        .key(format!("mcp-app/card/{}", meta.call_id))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .child(render_frame_card(s, cx, ctx, &meta, status, false));

    if !is_fullscreen {
        return inline_card;
    }

    let fk_backdrop = fullscreen_key.clone();
    let fk_esc = fullscreen_key.clone();
    let modal_body = render_frame_card(s, cx, ctx, &meta, status, true);

    let modal_overlay = el()
        .key(format!("mcp-app/modal/{}", meta.call_id))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(Color::BLACK.alpha(0.55))
        .padding(24.0)
        .center()
        .escape_band(EscapeBand::MODAL)
        .on_key(move |s: &mut State, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Escape {
                s.ui.set_open(fk_esc.clone(), false);
                tx.instant();
                true
            } else {
                false
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.set_open(fk_backdrop.clone(), false);
            tx.instant();
        })
        .child(
            el().w_full()
                .max_w(1040.0)
                .on_press(|_s: &mut State, _tx: &mut Tx| {})
                .child(modal_body),
        );

    inline_card.portal(OVERLAY_MODALS, modal_overlay)
}
