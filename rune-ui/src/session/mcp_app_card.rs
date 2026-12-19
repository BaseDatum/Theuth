//! Port of `crates/desktop/ui/src/components/chat/McpAppFrame.tsx` (`McpAppCard` & `McpAppFrame`)
//! and `crates/desktop/ui/src/mcp-app/{McpJsonRenderApp.tsx,payload.ts}`.
//!
//! Renders SEP-1865 MCP App cards and live interactive app frames inside the session transcript:
//! - Slim header bar: server badge (mono 11px), lifecycle status pill (`Running`, `Initializing`,
//!   `Ready`, `Error`, `Needs approval`, `Interrupted`, `Closed`), Q1 network/domain badge
//!   (`Offline`, `Offline (N blocked)`, `<host>`, `N domains`) with expandable declared-domains
//!   drawer, optional `resource_uri`, error counter toggle + error log drawer, refresh
//!   (`McpAppGetView` / `AppCallStatus`), open-in-pane trigger (`crate::panes::open_tile`),
//!   fullscreen expand/collapse (`Escape` / backdrop / Minimize exits), and close (`AppClose` +
//!   `ui/resource-teardown`).
//! - Live inline OS web view (`crate::web::web_view` with `WebSandbox::McpApp`) driven by the
//!   SEP-1865 JSON-RPC 2.0 host bridge (`crate::web::mcp_bridge`): CSP `<meta>` pre-injection,
//!   10 s handshake timeout, 500 ms teardown grace period, `size-changed` dynamic height, live
//!   theme / display-mode / container-width sync, `tools/call` & `resources/read` proxying, and
//!   `ui/open-link` external opening.
//! - Single live `web_view` across inline <-> fullscreen transitions (never duplicates the slot key
//!   or tears down the bridge when entering/exiting fullscreen).
//! - Native `McpJsonRenderApp` fallback (mirroring `payload.ts` + `McpJsonRenderApp.tsx`) for
//!   headless snapshots, `render_ui` payloads without remote HTML, and unavailable/timed-out views.
//! - Structured tool action controls (`AppCallTool` / `McpAppCallTool`), heavy-page gate
//!   (`Load view`), closed state (`Reopen`), and unavailable / retry fallback.
//!
//! Decoupling invariant: never imports `trellis` directly; opens panes via `crate::panes::open_tile`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use rune::{
    Color, Cursor, Cx, El, EscapeBand, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, row,
    text,
};
use serde_json::{Map, Value, json};

use crate::app::State;
use crate::icons;
use crate::panes::{DropEdge, TileKind};
use crate::rpc::ConnState;
use crate::session::surface::{FenceCtx, view_json_render_fence_with_ctx};
use crate::session::{CardCtx, Entry, EntryKind, ToolStatus};
use crate::theme::{Tok, font, tok};
use crate::ui::{
    BadgeVariant, ButtonProps, ButtonSize, ButtonVariant, OVERLAY_MODALS, badge, button_with,
    text_xs, text_xs_medium,
};
use crate::web::mcp_bridge::{
    self, BridgeConfig, DisplayMode, HANDSHAKE_TIMEOUT_MS, McpAppToolResultPayload, PageWeight,
};
use crate::web::{WebHeight, WebSandbox, WebSource, WebSpec, web_view};
use crate::wire::{methods, types};

// ---------------------------------------------------------------------------
// Module-local O(1) cache (no heavy JSON/HTML parsing in view())
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CachedView {
    view: Arc<types::McpAppView>,
    /// HTML with `<meta http-equiv="Content-Security-Policy">` pre-injected once on fetch.
    prepared_html: Arc<str>,
    weight: PageWeight,
    effective_domains: Vec<String>,
}

#[derive(Clone)]
struct PendingFetch {
    session_id: String,
    call_id: String,
    tool_name: String,
    input: Value,
    dark: bool,
    display_mode: DisplayMode,
    container_width: f32,
}

#[derive(Default)]
struct ViewCache {
    views: HashMap<String, CachedView>,
    inflight: HashSet<String>,
    fetched_once: HashSet<String>,
    fetch_errors: HashMap<String, String>,
    rpc_errors: HashMap<String, String>,
    app_results: HashMap<String, Arc<types::AppToolResult>>,
    mcp_results: HashMap<String, Arc<types::McpAppToolCallResult>>,
    pending_fetches: Vec<PendingFetch>,
}

static CARD_REVISION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Monotonic revision counter bumped when MCP App view cache or bridge state changes.
pub fn revision() -> u64 {
    CARD_REVISION.load(std::sync::atomic::Ordering::Relaxed)
}

fn bump_revision() {
    CARD_REVISION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn cache() -> &'static Mutex<ViewCache> {
    static CACHE: OnceLock<Mutex<ViewCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ViewCache::default()))
}

fn web_key_for(call_id: &str) -> String {
    format!("mcp-app/web/{call_id}")
}

fn frame_box_key_for(call_id: &str) -> String {
    format!("mcp-app/frame-box/{call_id}")
}

fn build_cached_view(view: types::McpAppView) -> CachedView {
    let effective_csp = if view.strict_offline {
        None
    } else {
        Some(&view.csp)
    };
    let prepared_html: Arc<str> = mcp_bridge::inject_meta_csp(&view.html, effective_csp).into();
    let weight = mcp_bridge::page_weight(&view.html);
    let effective_domains = if !view.declared_domains.is_empty() {
        view.declared_domains.clone()
    } else {
        let mut combined: Vec<String> = Vec::new();
        combined.extend(mcp_bridge::clean_domains(view.csp.connect_domains.as_deref()));
        combined.extend(mcp_bridge::clean_domains(view.csp.resource_domains.as_deref()));
        combined.extend(mcp_bridge::clean_domains(view.csp.frame_domains.as_deref()));
        combined.extend(mcp_bridge::clean_domains(view.csp.base_uri_domains.as_deref()));
        combined.sort();
        combined.dedup();
        combined
    };
    CachedView {
        view: Arc::new(view),
        prepared_html,
        weight,
        effective_domains,
    }
}

/// Pre-populate the MCP App view cache for fixture scenes (zero engine RPC).
pub fn seed_fixture_view(call_id: &str, view: types::McpAppView) {
    let cached = build_cached_view(view);
    if let Ok(mut g) = cache().lock() {
        g.inflight.remove(call_id);
        g.fetch_errors.remove(call_id);
        g.fetched_once.insert(call_id.to_owned());
        g.views.insert(call_id.to_owned(), cached);
    }
}

fn build_bridge_config(
    session_id: String,
    call_id: String,
    fallback_tool_name: &str,
    cached: &CachedView,
    dark: bool,
    display_mode: DisplayMode,
    container_width: f32,
) -> BridgeConfig {
    let tool_name = if !cached.view.remote_tool.trim().is_empty() {
        cached.view.remote_tool.clone()
    } else {
        fallback_tool_name.to_owned()
    };
    let csp = if cached.view.strict_offline {
        types::McpAppCsp::default()
    } else {
        cached.view.csp.clone()
    };
    BridgeConfig {
        web_key: web_key_for(&call_id),
        session_id,
        call_id,
        tool_name,
        csp,
        strict_offline: cached.view.strict_offline,
        html: cached.prepared_html.to_string(),
        html_sha256: cached.view.html_sha256.clone(),
        dark,
        display_mode,
        container_width,
        allow_open_link: true,
    }
}

fn arm_bridge_for_cached(
    session_id: String,
    call_id: String,
    tool_name: &str,
    input: Value,
    cached: &CachedView,
    dark: bool,
    display_mode: DisplayMode,
    container_width: f32,
    now_s: Option<f64>,
    tx: Option<&mut Tx>,
) {
    let wk = web_key_for(&call_id);
    let cfg = build_bridge_config(
        session_id,
        call_id,
        tool_name,
        cached,
        dark,
        display_mode,
        container_width,
    );
    let created = mcp_bridge::ensure_session(cfg, now_s);
    if created {
        if let (Some(now), Some(tx)) = (now_s, tx) {
            tx.wake_at(now + (HANDSHAKE_TIMEOUT_MS as f64) / 1000.0 + 0.05);
        }
        if input.is_object() {
            mcp_bridge::send_tool_input(&wk, input);
        }
        if !cached.view.content.is_null() || cached.view.structured_content.is_some() {
            mcp_bridge::send_tool_result(&wk, McpAppToolResultPayload::from_wire_view(&cached.view));
        }
    }
}

fn dispatch_fetch_view(
    s: &mut State,
    req: PendingFetch,
    force: bool,
    tx: &mut Tx,
) -> bool {
    let call_id = req.call_id.clone();

    if !force {
        let existing = cache().lock().ok().and_then(|g| {
            if g.inflight.contains(&call_id) {
                return Some(Err(()));
            }
            if let Some(cv) = g.views.get(&call_id) {
                return Some(Ok(cv.clone()));
            }
            None
        });
        match existing {
            Some(Ok(cv)) => {
                arm_bridge_for_cached(
                    req.session_id,
                    req.call_id,
                    &req.tool_name,
                    req.input,
                    &cv,
                    req.dark,
                    req.display_mode,
                    req.container_width,
                    Some(tx.clock()),
                    Some(tx),
                );
                return false;
            }
            Some(Err(())) => return false,
            None => {}
        }
    }

    if s.conn != ConnState::Open {
        if let Ok(mut g) = cache().lock() {
            if !g.pending_fetches.iter().any(|p| p.call_id == call_id) {
                g.pending_fetches.push(req);
            }
        }
        return false;
    }

    if let Ok(mut g) = cache().lock() {
        g.inflight.insert(call_id.clone());
        g.fetched_once.insert(call_id.clone());
        g.fetch_errors.remove(&call_id);
        if force {
            g.views.remove(&call_id);
        }
    }

    let sid = req.session_id.clone();
    let cid = req.call_id.clone();
    let tool_name = req.tool_name.clone();
    let input = req.input.clone();
    let dark = req.dark;
    let display_mode = req.display_mode;
    let container_width = req.container_width;

    s.rpc.call::<methods::McpAppGetView>(
        (sid.clone(), cid.clone()),
        move |_s, res, tx| {
            match res {
                Ok(view) => {
                    let cached = build_cached_view(view);
                    if let Ok(mut g) = cache().lock() {
                        g.inflight.remove(&cid);
                        g.fetch_errors.remove(&cid);
                        g.views.insert(cid.clone(), cached.clone());
                    }
                    arm_bridge_for_cached(
                        sid,
                        cid,
                        &tool_name,
                        input,
                        &cached,
                        dark,
                        display_mode,
                        container_width,
                        Some(tx.clock()),
                        Some(tx),
                    );
                }
                Err(err) => {
                    let msg = if err.message.trim().is_empty() {
                        "Failed to load MCP app view".to_owned()
                    } else {
                        err.message
                    };
                    if let Ok(mut g) = cache().lock() {
                        g.inflight.remove(&cid);
                        g.fetch_errors.insert(cid, msg);
                    }
                }
            }
            bump_revision();
            tx.instant();
        },
    );
    true
}

/// Advance pending MCP App view fetches (once RPC connects) and SEP-1865 bridge timers
/// (10 s handshake timeout, 500 ms teardown grace period).
///
/// Called from `session::poll`. Returns `true` only when visible UI state changed.
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    if s.conn == ConnState::Open {
        let queued: Vec<PendingFetch> = cache()
            .lock()
            .ok()
            .map(|mut g| {
                if g.pending_fetches.is_empty() {
                    Vec::new()
                } else {
                    std::mem::take(&mut g.pending_fetches)
                }
            })
            .unwrap_or_default();

        for req in queued {
            if dispatch_fetch_view(s, req, false, tx) {
                changed = true;
            }
        }
    }

    if mcp_bridge::poll(s, now, tx) {
        changed = true;
    }

    if changed {
        bump_revision();
    }
    changed
}

// ---------------------------------------------------------------------------
// Metadata & Native McpJsonRenderApp Fallback (payload.ts + McpJsonRenderApp.tsx)
// ---------------------------------------------------------------------------

/// Components excluded inside MCP App `json-render` views (`registry-mcp.tsx`).
/// Model3D / Scene3D require WebGL/host viewers; ActionButton / StreamControls / ResultBanner
/// require host-side chat controls that are absent in standalone MCP App surfaces.
pub const MCP_EXCLUDED_COMPONENTS: &[&str] = &[
    "Model3D",
    "Scene3D",
    "ActionButton",
    "StreamControls",
    "ResultBanner",
];

/// Extracted `render_ui` / `json-render` payload for the native fallback renderer.
#[derive(Clone, Debug, PartialEq)]
struct JsonRenderPayload {
    title: Option<String>,
    spec: Value,
    excluded_component: Option<&'static str>,
}

/// Recursively strip `null` object properties so LLM-emitted nulls do not override optional props
/// (`crates/desktop/ui/src/mcp-app/payload.ts#stripNullFields`).
fn strip_null_fields(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(strip_null_fields).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if !v.is_null() {
                    out.insert(k, strip_null_fields(v));
                }
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Extract concatenated text from an MCP `CallToolResult` (`content` array of `{type:"text",text}`),
/// or plain string / `{ output | text }` fallback (`payload.ts#extractResultText`).
fn extract_result_text(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(s.clone())
            }
        }
        Value::Array(blocks) => {
            let parts: Vec<&str> = blocks
                .iter()
                .filter_map(|b| {
                    let obj = b.as_object()?;
                    let ty = obj.get("type").and_then(Value::as_str);
                    if ty.is_none() || ty == Some("text") {
                        obj.get("text").and_then(Value::as_str)
                    } else {
                        None
                    }
                })
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join("\n"))
            }
        }
        Value::Object(map) => {
            if let Some(content) = map.get("content") {
                if let Some(txt) = extract_result_text(content) {
                    return Some(txt);
                }
            }
            if let Some(s) = map.get("output").and_then(Value::as_str) {
                if !s.trim().is_empty() {
                    return Some(s.to_owned());
                }
            }
            if let Some(s) = map.get("text").and_then(Value::as_str) {
                if !s.trim().is_empty() {
                    return Some(s.to_owned());
                }
            }
            None
        }
        _ => None,
    }
}

fn find_excluded_component(spec: &Value) -> Option<&'static str> {
    let elements = spec.get("elements").and_then(Value::as_object)?;
    for node in elements.values() {
        let Some(ty) = node.get("type").and_then(Value::as_str) else {
            continue;
        };
        if let Some(&excluded) = MCP_EXCLUDED_COMPONENTS.iter().find(|&&name| name == ty) {
            return Some(excluded);
        }
    }
    None
}

fn try_extract_payload_from_object(obj: &Map<String, Value>) -> Option<JsonRenderPayload> {
    let title = obj
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Shape 1: `{ spec: { root, elements, ... }, title? }` (standard `render_ui` payload)
    if let Some(raw_spec) = obj.get("spec") {
        let spec_val = match raw_spec {
            Value::Object(_) => Some(raw_spec.clone()),
            Value::String(s) => serde_json::from_str::<Value>(s).ok(),
            _ => None,
        };
        if let Some(spec) = spec_val {
            if spec.get("root").and_then(Value::as_str).is_some()
                && spec.get("elements").and_then(Value::as_object).is_some()
            {
                let cleaned = strip_null_fields(spec);
                let excluded = find_excluded_component(&cleaned);
                return Some(JsonRenderPayload {
                    title,
                    spec: cleaned,
                    excluded_component: excluded,
                });
            }
        }
    }

    // Shape 2: direct `{ root, elements, ... }` spec object
    if obj.get("root").and_then(Value::as_str).is_some()
        && obj.get("elements").and_then(Value::as_object).is_some()
    {
        let cleaned = strip_null_fields(Value::Object(obj.clone()));
        let excluded = find_excluded_component(&cleaned);
        return Some(JsonRenderPayload {
            title,
            spec: cleaned,
            excluded_component: excluded,
        });
    }

    None
}

/// Extract a native `McpJsonRenderApp` payload from tool input, streaming partial JSON args,
/// fetched view content, or tool output (`payload.ts`).
fn extract_json_render_payload(
    input: &Value,
    output: &Option<Value>,
    partial_args: Option<&str>,
    cached_view: Option<&types::McpAppView>,
) -> Option<JsonRenderPayload> {
    // 1. Prefer structured tool output / fetched view structuredContent when available.
    if let Some(view) = cached_view {
        if let Some(sc) = view.structured_content.as_ref().and_then(Value::as_object) {
            if let Some(p) = try_extract_payload_from_object(sc) {
                return Some(p);
            }
        }
        if let Some(txt) = extract_result_text(&view.content) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&txt) {
                if let Some(p) = try_extract_payload_from_object(&map) {
                    return Some(p);
                }
            }
        }
    }

    if let Some(out) = output {
        if let Some(sc) = out
            .get("structuredContent")
            .or_else(|| out.get("structured"))
            .and_then(Value::as_object)
        {
            if let Some(p) = try_extract_payload_from_object(sc) {
                return Some(p);
            }
        }
        if let Some(obj) = out.as_object() {
            if let Some(p) = try_extract_payload_from_object(obj) {
                return Some(p);
            }
        }
        if let Some(txt) = extract_result_text(out) {
            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&txt) {
                if let Some(p) = try_extract_payload_from_object(&map) {
                    return Some(p);
                }
            }
        }
    }

    // 2. Tool input object (`render_ui` passes `{ spec, title? }` in tool arguments).
    if let Some(obj) = input.as_object() {
        if let Some(p) = try_extract_payload_from_object(obj) {
            return Some(p);
        }
    }

    // 3. Streaming partial arguments repaired via `mcp_bridge::repair_partial_tool_args`.
    if let Some(raw) = partial_args {
        if let Some(map) = mcp_bridge::repair_partial_tool_args(raw) {
            if let Some(p) = try_extract_payload_from_object(&map) {
                return Some(p);
            }
        }
    }

    None
}

/// Structured metadata extracted from `EntryKind::Tool` (`meta`, `input`, `output`).
struct McpAppMeta {
    call_id: String,
    tool_name: String,
    server: String,
    instance_id: String,
    resource_uri: Option<String>,
    html_sha256: Option<String>,
    prefers_border: bool,
    unavailable_reason: Option<String>,
    strict_offline: bool,
    declared_domains: Vec<String>,
    csp_domains_count: u32,
    heavy_gate: bool,
    actions: Vec<McpAppAction>,
    input: Value,
    output: Option<Value>,
    partial_args: Option<String>,
    output_text: Option<String>,
    structured: Option<Value>,
    is_error: bool,
}

impl McpAppMeta {
    /// True when the engine recorded a fetchable SEP-1865 HTML view (`McpAppRef` from `reduce.rs`)
    /// rather than a synthetic/inline metadata stub (e.g. headless fixture `tf-mcp`).
    fn has_remote_view(&self) -> bool {
        self.resource_uri
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .html_sha256
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }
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
    if let Some(txt) = extract_result_text(val) {
        return Some(txt);
    }
    match val {
        Value::String(s) => Some(s.clone()),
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

fn extract_actions(
    meta_obj: Option<&serde_json::Map<String, Value>>,
    input: &Value,
    output: &Option<Value>,
) -> Vec<McpAppAction> {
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
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let html_sha256 = app_obj
        .and_then(|m| m.get("html_sha256").or_else(|| m.get("htmlSha256")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let prefers_border = app_obj
        .and_then(|m| m.get("prefers_border").or_else(|| m.get("prefersBorder")))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let unavailable_reason = app_obj
        .and_then(|m| {
            m.get("unavailable_reason")
                .or_else(|| m.get("unavailableReason"))
                .or_else(|| m.get("unavailable"))
        })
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
        declared_domains.reserve(csp_domains_count as usize);
    }

    let heavy_gate = app_obj
        .and_then(|m| m.get("heavy_gate").or_else(|| m.get("heavyGate")))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let partial_args = meta
        .get("partial_args")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let actions = extract_actions(app_obj, input, output);
    let output_text = extract_output_text(output);
    let structured = output
        .as_ref()
        .and_then(|o| {
            o.get("structured")
                .or_else(|| o.get("structuredContent"))
                .cloned()
        })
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
        html_sha256,
        prefers_border,
        unavailable_reason,
        strict_offline,
        declared_domains,
        csp_domains_count,
        heavy_gate,
        actions,
        input: input.clone(),
        output: output.clone(),
        partial_args,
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

fn build_tool_result_payload_from_meta(meta: &McpAppMeta) -> Option<McpAppToolResultPayload> {
    let out = meta.output.as_ref()?;
    let content = if let Some(c) = out.get("content") {
        c.clone()
    } else if let Some(txt) = &meta.output_text {
        json!([{ "type": "text", "text": txt }])
    } else {
        json!([{ "type": "text", "text": out.to_string() }])
    };
    let structured_content = out
        .get("structuredContent")
        .or_else(|| out.get("structured"))
        .cloned();
    let result_meta = out.get("_meta").cloned();
    Some(McpAppToolResultPayload {
        content,
        structured_content,
        meta: result_meta,
        is_error: meta.is_error,
    })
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
    t: &Tok,
    status: ToolStatus,
    closed: bool,
    loading: bool,
    initializing: bool,
    timed_out: bool,
    has_fetch_error: bool,
    call_status: Option<&str>,
) -> El {
    let (label, bg, border, fg) = if closed {
        ("Closed", t.bg_layer_2, t.border_subtle, t.fg_tertiary)
    } else if loading || status == ToolStatus::Running || call_status == Some("running") {
        ("Running", t.status_info_bg, t.status_info_border, t.status_info_fg)
    } else if timed_out
        || has_fetch_error
        || status == ToolStatus::Error
        || call_status == Some("failed")
        || call_status == Some("unavailable")
    {
        (
            "Error",
            t.status_danger_bg,
            t.status_danger_border,
            t.status_danger_fg,
        )
    } else if call_status == Some("needs_approval") {
        (
            "Needs approval",
            t.status_warning_bg,
            t.status_warning_border,
            t.status_warning_fg,
        )
    } else if status == ToolStatus::Interrupted {
        (
            "Interrupted",
            t.status_warning_bg,
            t.status_warning_border,
            t.status_warning_fg,
        )
    } else if initializing {
        (
            "Initializing",
            t.status_info_bg,
            t.status_info_border,
            t.status_info_fg,
        )
    } else {
        (
            "Ready",
            t.status_success_bg,
            t.status_success_border,
            t.status_success_fg,
        )
    };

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
    req: PendingFetch,
    req_id: Option<String>,
    tx: &mut Tx,
) {
    let cid = req.call_id.clone();
    let wk = web_key_for(&cid);
    mcp_bridge::reset_session(&wk);
    if let Ok(mut g) = cache().lock() {
        g.rpc_errors.remove(&cid);
        g.fetch_errors.remove(&cid);
    }

    // If an app_call_tool request_id is tracked, poll `AppCallStatus` as well.
    if let Some(rid) = req_id {
        let cid_status = cid.clone();
        s.rpc
            .call::<methods::AppCallStatus>((rid,), move |_s, res, tx| {
                if let Ok(mut g) = cache().lock() {
                    match res {
                        Ok(app_res) => {
                            g.app_results.insert(cid_status, Arc::new(app_res));
                        }
                        Err(e) => {
                            g.rpc_errors.insert(cid_status, e.to_string());
                        }
                    }
                }
                tx.instant();
            });
    }

    dispatch_fetch_view(s, req, true, tx);
    tx.instant();
}

/// Render a native `McpJsonRenderApp` surface (`crates/desktop/ui/src/mcp-app/McpJsonRenderApp.tsx`)
/// as a zero-webview fallback for headless mode, inline `render_ui` specs, or unavailable views.
fn render_json_render_fallback(
    s: &State,
    cx: &mut Cx<State>,
    t: &Tok,
    session_id: &str,
    call_id: &str,
    payload: &JsonRenderPayload,
    streaming: bool,
) -> El {
    let mut wrap = col()
        .key(format!("mcp-app/json-render/{call_id}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0);

    if let Some(title) = &payload.title {
        wrap = wrap.child(
            text(title.clone())
                .font(text_xs_medium())
                .color(t.fg_primary)
                .w_full()
                .wrap(),
        );
    }

    if let Some(excluded) = payload.excluded_component {
        return wrap.child(
            row()
                .w_full()
                .items_center()
                .gap(6.0)
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.status_warning_bg)
                .border(1.0, t.status_warning_border)
                .child(icons::triangle_alert(13.0, t.status_warning_fg))
                .child(
                    text(format!(
                        "Component `{excluded}` is not permitted in sandboxed MCP App surfaces."
                    ))
                    .font(text_xs())
                    .color(t.status_warning_fg)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
                ),
        );
    }

    let spec_json = serde_json::to_string(&payload.spec).unwrap_or_default();
    let fence_ctx = FenceCtx {
        streaming,
        session_id: session_id.to_owned(),
        bare: false,
        deck: None,
    };
    let rendered = view_json_render_fence_with_ctx(
        s,
        cx,
        &format!("mcp-app/surface/{call_id}"),
        &spec_json,
        &fence_ctx,
    );
    wrap.child(rendered)
}

#[allow(clippy::too_many_arguments)]
fn render_frame_card(
    s: &State,
    cx: &mut Cx<State>,
    ctx: &CardCtx<'_>,
    meta: &McpAppMeta,
    status: ToolStatus,
    in_fullscreen: bool,
    dark: bool,
    container_width: f32,
) -> El {
    let t = tok(cx);
    let call_id = meta.call_id.clone();
    let session_id = ctx.session_id.to_owned();
    let web_key = web_key_for(&call_id);
    let frame_box_key = frame_box_key_for(&call_id);

    let domains_key = format!("mcp-app/domains/{call_id}");
    let errors_key = format!("mcp-app/errors/{call_id}");
    let fullscreen_key = format!("mcp-app/fullscreen/{call_id}");
    let loaded_key = format!("mcp-app/loaded/{call_id}");
    let closed_key = format!("mcp-app/closed/{call_id}");
    let action_loading_key = format!("mcp-app/action-loading/{call_id}");
    let req_id_key = format!("mcp-app/req-id/{call_id}");

    let domains_open = s.ui.is_open(&domains_key);
    let errors_open = s.ui.is_open(&errors_key);
    let loaded = s.ui.is_open(&loaded_key);
    let closed = s.ui.is_open(&closed_key);
    let action_loading = s.ui.is_open(&action_loading_key);

    // O(1) snapshot from module-local ViewCache (zero JSON/HTML parsing in view()).
    let (cached_view, fetch_inflight, fetch_error, rpc_error, last_app_result, last_mcp_result) =
        cache()
            .lock()
            .ok()
            .map(|g| {
                (
                    g.views.get(&call_id).cloned(),
                    g.inflight.contains(&call_id),
                    g.fetch_errors.get(&call_id).cloned(),
                    g.rpc_errors.get(&call_id).cloned(),
                    g.app_results.get(&call_id).cloned(),
                    g.mcp_results.get(&call_id).cloned(),
                )
            })
            .unwrap_or((None, false, None, None, None, None));

    let loading = fetch_inflight || action_loading;
    let headless = rune::is_headless();
    let display_mode = if in_fullscreen {
        DisplayMode::Fullscreen
    } else {
        DisplayMode::Inline
    };

    // Bridge snapshot (O(1) mutex read).
    let mut bridge_snap = mcp_bridge::snapshot(&web_key, &call_id);

    // Whether this card has an active, renderable OS web view right now.
    let can_mount_webview = !closed
        && !headless
        && cached_view.is_some()
        && fetch_error.is_none()
        && !bridge_snap.timed_out
        && (!meta.heavy_gate || loaded);

    // Synchronize live host context & tool lifecycle state into the SEP-1865 bridge (O(1),
    // deduplicated internally so repeated view() passes post zero redundant messages).
    if can_mount_webview {
        if let Some(cv) = &cached_view {
            arm_bridge_for_cached(
                session_id.clone(),
                call_id.clone(),
                &meta.tool_name,
                meta.input.clone(),
                cv,
                dark,
                display_mode,
                container_width,
                None,
                None,
            );
            mcp_bridge::sync_host_context(&web_key, dark, display_mode, container_width);

            match status {
                ToolStatus::Running => {
                    if let Some(raw_partial) = meta.partial_args.as_deref() {
                        mcp_bridge::send_tool_input_partial(&web_key, raw_partial);
                    }
                }
                ToolStatus::Interrupted => {
                    mcp_bridge::send_tool_cancelled(&web_key, "Tool call interrupted");
                }
                ToolStatus::Done | ToolStatus::Error => {
                    if meta.input.is_object() {
                        mcp_bridge::send_tool_input(&web_key, meta.input.clone());
                    }
                    if !cv.view.content.is_null() || cv.view.structured_content.is_some() {
                        mcp_bridge::send_tool_result(
                            &web_key,
                            McpAppToolResultPayload::from_wire_view(&cv.view),
                        );
                    } else if let Some(payload) = build_tool_result_payload_from_meta(meta) {
                        mcp_bridge::send_tool_result(&web_key, payload);
                    }
                }
            }
            bridge_snap = mcp_bridge::snapshot(&web_key, &call_id);
        }
    }

    let initializing = can_mount_webview && !bridge_snap.initialized && !bridge_snap.timed_out;

    // Effective view domains & strict-offline flag (prefer fetched view over initial meta).
    let effective_domains: Vec<String> = cached_view
        .as_ref()
        .map(|v| v.effective_domains.clone())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| meta.declared_domains.clone());
    let declared_count = effective_domains
        .len()
        .max(meta.csp_domains_count as usize);
    let strict_offline = cached_view
        .as_ref()
        .map(|v| v.view.strict_offline)
        .unwrap_or(meta.strict_offline);
    let prefers_border = cached_view
        .as_ref()
        .and_then(|v| v.view.prefers_border)
        .unwrap_or(meta.prefers_border);
    let resource_uri = cached_view
        .as_ref()
        .map(|v| v.view.resource_uri.as_str())
        .filter(|s| !s.is_empty())
        .or(meta.resource_uri.as_deref())
        .map(str::to_owned);

    // Collect runtime / RPC / bridge errors for the header error badge & drawer.
    let mut errors: Vec<String> = Vec::new();
    if let Some(err) = &fetch_error {
        errors.push(err.clone());
    }
    if let Some(reason) = &bridge_snap.unavailable_reason {
        if !errors.contains(reason) {
            errors.push(reason.clone());
        }
    }
    if let Some(err) = &rpc_error {
        if !errors.contains(err) {
            errors.push(err.clone());
        }
    }
    for err in &bridge_snap.errors {
        if !errors.contains(err) {
            errors.push(err.clone());
        }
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
            if !txt.trim().is_empty() && !errors.contains(txt) {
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
            &t,
            status,
            closed,
            loading,
            initializing,
            bridge_snap.timed_out,
            fetch_error.is_some(),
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

    if let Some(uri) = &resource_uri {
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

    // Refresh button (resets bridge session, calls AppCallStatus if tracked + McpAppGetView)
    {
        let req = PendingFetch {
            session_id: session_id.clone(),
            call_id: call_id.clone(),
            tool_name: meta.tool_name.clone(),
            input: meta.input.clone(),
            dark,
            display_mode,
            container_width,
        };
        let rid_k = req_id_key.clone();
        header_right = header_right.child(small_header_icon_btn(
            format!("mcp-app/refresh/{call_id}"),
            icons::refresh_cw(13.0, t.fg_secondary),
            "Refresh app view & call status",
            &t,
            move |s, tx| {
                let req_id = s.ui.highlighted(&rid_k).map(str::to_owned);
                dispatch_refresh(s, req.clone(), req_id, tx);
            },
        ));
    }

    // Open in pane trigger (`crate::panes::open_tile`)
    {
        let sid = session_id.clone();
        let cid = call_id.clone();
        let title = format!("App · {}", meta.server);
        let uri = resource_uri.clone();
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
        let wk = web_key.clone();
        header_right = header_right.child(small_header_icon_btn(
            format!(
                "mcp-app/fs/{call_id}/{}",
                if in_fullscreen { "min" } else { "max" }
            ),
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
                let next_fs = !s.ui.is_open(&fk);
                s.ui.set_open(fk.clone(), next_fs);
                mcp_bridge::sync_host_context(
                    &wk,
                    dark,
                    if next_fs {
                        DisplayMode::Fullscreen
                    } else {
                        DisplayMode::Inline
                    },
                    container_width,
                );
                tx.instant();
            },
        ));
    }

    // Close app instance button (`ui/resource-teardown` + `AppClose`)
    if !ctx.read_only && !closed {
        let inst = meta.instance_id.clone();
        let cid_close = call_id.clone();
        let wk = web_key.clone();
        let ck = closed_key.clone();
        let fk = fullscreen_key.clone();
        header_right = header_right.child(small_header_icon_btn(
            format!("mcp-app/close/{call_id}"),
            icons::x(13.0, t.fg_secondary),
            "Close app instance",
            &t,
            move |s, tx| {
                s.ui.set_open(ck.clone(), true);
                s.ui.set_open(fk.clone(), false);
                mcp_bridge::teardown(&wk, Some(tx.clock()), Some(tx));
                let cid2 = cid_close.clone();
                s.rpc
                    .call::<methods::AppClose>((inst.clone(),), move |_s, res, tx| {
                        if let Err(e) = res {
                            if let Ok(mut g) = cache().lock() {
                                g.rpc_errors.insert(cid2, e.to_string());
                            }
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
        .radius(12.0)
        .clip_soft(0.0)
        .fill(t.background)
        .border(
            1.0,
            if prefers_border {
                t.border_subtle
            } else {
                t.border_subtle.alpha(0.5)
            },
        )
        .child(header)
        .child(el().w_full().h(1.0).fill(t.border_subtle));

    if in_fullscreen {
        card = card.h_full().min_h(0.0);
    }

    // Expandable declared-domains drawer (with close button matching React `McpAppFrame.tsx`)
    if domains_open && declared_count > 0 {
        let dk_close = domains_key.clone();
        let mut drawer = col()
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(4.0)
            .fill(t.bg_layer_1)
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(8.0)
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
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap(),
                    )
                    .child(small_header_icon_btn(
                        format!("mcp-app/domains-close/{call_id}"),
                        icons::x(11.0, t.fg_tertiary),
                        "Hide declared domains",
                        &t,
                        move |s, tx| {
                            s.ui.set_open(dk_close.clone(), false);
                            tx.instant();
                        },
                    )),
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
                        .child(
                            text(dom.clone())
                                .font(text_11_mono(400.0))
                                .color(t.fg_primary),
                        ),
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
            .max_h(200.0)
            .px(12.0)
            .py(8.0)
            .gap(4.0)
            .fill(t.status_danger_bg)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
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

    // Closed state
    if closed {
        let ck = closed_key.clone();
        let has_remote = meta.has_remote_view();
        let reopen_req = PendingFetch {
            session_id: session_id.clone(),
            call_id: call_id.clone(),
            tool_name: meta.tool_name.clone(),
            input: meta.input.clone(),
            dark,
            display_mode: DisplayMode::Inline,
            container_width,
        };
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
                .child(
                    button_with(
                        cx,
                        "Reopen",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("mcp-app/reopen/{call_id}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        s.ui.set_open(ck.clone(), false);
                        if has_remote && !rune::is_headless() {
                            mcp_bridge::reset_session(&web_key_for(&reopen_req.call_id));
                            dispatch_fetch_view(s, reopen_req.clone(), false, tx);
                        }
                        tx.instant();
                    }),
                ),
        );
        return card;
    }

    // Heavy-page gate (`McpAppFrame.tsx`: "This interactive view is large — Load view").
    // Note: per `page-weight.ts:4`, desktop does not auto-gate by byte size; only explicit
    // `meta.heavy_gate` gates loading.
    if meta.heavy_gate && !loaded && cached_view.is_none() {
        let lk_gate = loaded_key.clone();
        let req = PendingFetch {
            session_id: session_id.clone(),
            call_id: call_id.clone(),
            tool_name: meta.tool_name.clone(),
            input: meta.input.clone(),
            dark,
            display_mode,
            container_width,
        };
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
                        dispatch_refresh(s, req.clone(), None, tx);
                    }),
                ),
        );
        return card;
    }

    // Structured tool action controls bar (`AppCallTool` / `McpAppCallTool`), kept intact
    // above the live view or fallback body when declared in metadata.
    if !meta.actions.is_empty() && !ctx.read_only {
        let mut actions_row = row()
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(6.0)
            .px(12.0)
            .py(8.0)
            .fill(t.bg_layer_1.alpha(0.5));
        for action in &meta.actions {
            let sid = session_id.clone();
            let cid = call_id.clone();
            let inst = meta.instance_id.clone();
            let act = action.clone();
            let lk = action_loading_key.clone();
            let rid_k = req_id_key.clone();
            let btn = button_with(
                cx,
                vec![
                    icons::play(11.0, t.foreground),
                    text(action.label.clone())
                        .font(text_xs_medium())
                        .color(t.foreground),
                ],
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("mcp-app/action/{call_id}/{}", action.id))
                    .has_svg(true)
                    .disabled(loading),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_open(lk.clone(), true);
                if let Ok(mut g) = cache().lock() {
                    g.rpc_errors.remove(&cid);
                }
                let req_id = format!("req-{}-{}", cid, tx.unix_ms());
                s.ui.set_highlighted(rid_k.clone(), req_id.clone());

                if let Some(remote_tool) = act.remote_tool.clone() {
                    let lk2 = lk.clone();
                    let cid2 = cid.clone();
                    s.rpc.call::<methods::McpAppCallTool>(
                        (sid.clone(), cid.clone(), remote_tool, act.args.clone()),
                        move |s, res, tx| {
                            s.ui.set_open(lk2, false);
                            if let Ok(mut g) = cache().lock() {
                                match res {
                                    Ok(out) => {
                                        g.mcp_results.insert(cid2, Arc::new(out));
                                    }
                                    Err(e) => {
                                        g.rpc_errors.insert(cid2, e.to_string());
                                    }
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
                    let cid2 = cid.clone();
                    s.rpc
                        .call::<methods::AppCallTool>((call_args,), move |s, res, tx| {
                            s.ui.set_open(lk2, false);
                            if let Ok(mut g) = cache().lock() {
                                match res {
                                    Ok(out) => {
                                        g.app_results.insert(cid2, Arc::new(out));
                                    }
                                    Err(e) => {
                                        g.rpc_errors.insert(cid2, e.to_string());
                                    }
                                }
                            }
                            tx.instant();
                        });
                }
                tx.instant();
            });
            actions_row = actions_row.child(btn);
        }
        card = card
            .child(actions_row)
            .child(el().w_full().h(1.0).fill(t.border_subtle));
    }

    // -----------------------------------------------------------------------
    // Live OS WebView path (SEAM W `crate::web::web_view` + SEP-1865 bridge)
    // -----------------------------------------------------------------------
    if can_mount_webview {
        if let Some(cv) = &cached_view {
            let frame_h = mcp_bridge::frame_height(bridge_snap.height, None);
            let spec = WebSpec {
                key: web_key.clone(),
                source: WebSource::Html {
                    html: cv.prepared_html.to_string(),
                    base_url: None,
                },
                height: if in_fullscreen {
                    WebHeight::Fill
                } else {
                    WebHeight::Fixed(frame_h)
                },
                themed: true,
                sandbox: WebSandbox::McpApp,
                transparent: true,
            };

            let wk_ev = web_key.clone();
            let web_el = web_view(&spec, cx, move |s, ev, tx| {
                mcp_bridge::handle_web_event(&wk_ev, s, ev, tx);
            });

            let mut frame_box = col()
                .key(frame_box_key)
                .w_full()
                .min_w(0.0)
                .child(web_el);
            if in_fullscreen {
                frame_box = frame_box.grow(1.0).h_full().min_h(0.0);
            }

            if initializing {
                let weight_label = mcp_bridge::describe_weight(cv.weight);
                card = card.child(
                    row()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(8.0)
                        .px(12.0)
                        .py(4.0)
                        .fill(t.bg_layer_1.alpha(0.6))
                        .child(
                            row()
                                .items_center()
                                .gap(6.0)
                                .child(icons::loader_2(12.0, t.fg_secondary))
                                .child(
                                    text("Initializing interactive MCP app…")
                                        .font(text_11(400.0))
                                        .color(t.fg_secondary),
                                ),
                        )
                        .child(
                            text(weight_label)
                                .font(text_11_mono(400.0))
                                .color(t.fg_tertiary),
                        ),
                );
            }

            card = card.child(frame_box);
            return card;
        }
    }

    // -----------------------------------------------------------------------
    // Fallback / Loading / Headless / Unavailable-at-runtime body
    // -----------------------------------------------------------------------
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(12.0)
        .gap(10.0);

    if in_fullscreen {
        body = body
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
    }

    // Runtime fetch error or 10 s handshake timeout banner with Retry button
    if let Some(err_reason) = fetch_error
        .as_deref()
        .or(bridge_snap.unavailable_reason.as_deref())
    {
        let retry_req = PendingFetch {
            session_id: session_id.clone(),
            call_id: call_id.clone(),
            tool_name: meta.tool_name.clone(),
            input: meta.input.clone(),
            dark,
            display_mode,
            container_width,
        };
        body = body.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(10.0)
                .px(10.0)
                .py(8.0)
                .radius(8.0)
                .fill(t.status_danger_bg)
                .border(1.0, t.status_danger_border)
                .child(
                    row()
                        .items_center()
                        .gap(6.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(icons::triangle_alert(13.0, t.status_danger_fg))
                        .child(
                            text(format!("Interactive view unavailable: {err_reason}"))
                                .font(text_xs())
                                .color(t.status_danger_fg)
                                .grow(1.0)
                                .min_w(0.0)
                                .wrap(),
                        ),
                )
                .child(
                    button_with(
                        cx,
                        "Retry",
                        ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                            .key(format!("mcp-app/retry/{call_id}")),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        dispatch_refresh(s, retry_req.clone(), None, tx);
                    }),
                ),
        );
    } else if loading {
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

    // Native `McpJsonRenderApp` fallback (for `render_ui` specs in headless mode,
    // before remote HTML arrives, or when the remote view failed/timed out).
    let json_render_payload = extract_json_render_payload(
        &meta.input,
        &meta.output,
        meta.partial_args.as_deref(),
        cached_view.as_ref().map(|c| c.view.as_ref()),
    );

    if let Some(payload) = &json_render_payload {
        body = body.child(render_json_render_fallback(
            s,
            cx,
            &t,
            &session_id,
            &call_id,
            payload,
            status == ToolStatus::Running,
        ));
    } else if let Some(cv) = &cached_view {
        // Headless or timed-out fallback with fetched HTML snapshot metadata + tool content.
        let html_summary = extract_html_summary(&cv.view.html);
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
                                text(mcp_bridge::describe_weight(cv.weight))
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
        if !cv.view.content.is_null() {
            body = body.child(
                col()
                    .w_full()
                    .max_h(if in_fullscreen { 480.0 } else { 220.0 })
                    .px(10.0)
                    .py(8.0)
                    .radius(8.0)
                    .fill(t.bg_layer_1)
                    .border(1.0, t.border_subtle)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        text(compact_json_preview(&cv.view.content, 2400))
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
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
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
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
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
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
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
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(
                    text(out_txt.clone())
                        .font(text_12_mono(400.0))
                        .color(t.fg_primary)
                        .w_full()
                        .wrap()
                        .selectable(true),
                ),
        );
    } else if !loading {
        let fetch_req = PendingFetch {
            session_id: session_id.clone(),
            call_id: call_id.clone(),
            tool_name: meta.tool_name.clone(),
            input: meta.input.clone(),
            dark,
            display_mode,
            container_width,
        };
        body = body.child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .gap(8.0)
                .child(
                    text(format!(
                        "MCP App `{}` ready — fetch interactive view or open in pane.",
                        meta.tool_name
                    ))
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
                        dispatch_refresh(s, fetch_req.clone(), None, tx);
                    }),
                ),
        );
    }

    card = card.child(body);
    card
}

/// Compact inline placeholder shown in the transcript slot while the single live `web_view` is
/// presented inside the fullscreen modal portal (prevents duplicate native-view keys and preserves
/// live WebView state across inline <-> fullscreen transitions).
fn render_fullscreen_inline_placeholder(
    cx: &mut Cx<State>,
    t: &Tok,
    meta: &McpAppMeta,
    fullscreen_key: String,
    dark: bool,
    container_width: f32,
) -> El {
    let wk = web_key_for(&meta.call_id);
    row()
        .w_full()
        .items_center()
        .justify_between()
        .gap(10.0)
        .px(14.0)
        .py(10.0)
        .radius(12.0)
        .fill(t.bg_layer_1)
        .border(1.0, t.border_subtle)
        .child(
            row()
                .items_center()
                .gap(8.0)
                .min_w(0.0)
                .grow(1.0)
                .child(icons::app_window(14.0, t.fg_secondary))
                .child(
                    text(format!("Viewing {} in fullscreen", meta.server))
                        .font(text_xs_medium())
                        .color(t.fg_secondary)
                        .truncate(),
                ),
        )
        .child(
            button_with(
                cx,
                "Exit fullscreen",
                ButtonProps::new(ButtonVariant::Outline, ButtonSize::Xs)
                    .key(format!("mcp-app/fs-placeholder-exit/{}", meta.call_id)),
            )
            .on_press(move |s: &mut State, tx: &mut Tx| {
                s.ui.set_open(fullscreen_key.clone(), false);
                mcp_bridge::sync_host_context(&wk, dark, DisplayMode::Inline, container_width);
                tx.instant();
            }),
        )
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

    // Server-side unavailable fallback (`McpAppCard` when `unavailable_reason` is present)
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

        if let Some(payload) = extract_json_render_payload(
            &meta.input,
            &meta.output,
            meta.partial_args.as_deref(),
            None,
        ) {
            fallback = fallback.child(render_json_render_fallback(
                s,
                cx,
                &t,
                ctx.session_id,
                &meta.call_id,
                &payload,
                status == ToolStatus::Running,
            ));
        } else if let Some(out_txt) = &meta.output_text {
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
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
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

    let dark = cx.system_dark();
    let fullscreen_key = format!("mcp-app/fullscreen/{}", meta.call_id);
    let closed_key = format!("mcp-app/closed/{}", meta.call_id);
    let loaded_key = format!("mcp-app/loaded/{}", meta.call_id);
    let is_fullscreen = s.ui.is_open(&fullscreen_key);
    let is_closed = s.ui.is_open(&closed_key);
    let is_loaded = s.ui.is_open(&loaded_key);

    let frame_box_key = frame_box_key_for(&meta.call_id);
    let container_width = cx
        .layout_size(&frame_box_key)
        .map(|sz| sz[0])
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or_else(|| {
            if ctx.pane_width.is_finite() && ctx.pane_width > 0.0 {
                ctx.pane_width
            } else {
                720.0
            }
        });

    let should_auto_fetch = meta.has_remote_view()
        && !rune::is_headless()
        && !is_closed
        && (!meta.heavy_gate || is_loaded);

    let mount_req = PendingFetch {
        session_id: ctx.session_id.to_owned(),
        call_id: meta.call_id.clone(),
        tool_name: meta.tool_name.clone(),
        input: meta.input.clone(),
        dark,
        display_mode: if is_fullscreen {
            DisplayMode::Fullscreen
        } else {
            DisplayMode::Inline
        },
        container_width,
    };

    // Cover the case where `meta.has_remote_view()` transitions from false -> true while the card
    // is already mounted (e.g. ToolCallFinished adds `mcp_app.resource_uri` after initial mount).
    // O(1) push under mutex; actual RPC runs asynchronously in `on_mount` or `poll`.
    if should_auto_fetch {
        if let Ok(mut g) = cache().lock() {
            let cid = &mount_req.call_id;
            if !g.views.contains_key(cid)
                && !g.inflight.contains(cid)
                && !g.fetched_once.contains(cid)
                && !g.pending_fetches.iter().any(|p| &p.call_id == cid)
            {
                g.pending_fetches.push(mount_req.clone());
            }
        }
    }

    let unmount_web_key = web_key_for(&meta.call_id);

    // Outer wrapper stays mounted across inline <-> fullscreen transitions so the SEP-1865
    // bridge session and underlying WebView stay alive without reload.
    let inline_child = if is_fullscreen {
        render_fullscreen_inline_placeholder(
            cx,
            &t,
            &meta,
            fullscreen_key.clone(),
            dark,
            container_width,
        )
    } else {
        render_frame_card(s, cx, ctx, &meta, status, false, dark, container_width)
    };

    let inline_card = el()
        .key(format!("mcp-app/card/{}", meta.call_id))
        .w_full()
        .min_w(0.0)
        .my(8.0)
        .on_mount(move |s: &mut State, tx: &mut Tx| {
            if should_auto_fetch {
                let already_tried = cache()
                    .lock()
                    .ok()
                    .map(|g| {
                        g.fetched_once.contains(&mount_req.call_id)
                            && !g.views.contains_key(&mount_req.call_id)
                    })
                    .unwrap_or(false);
                if !already_tried {
                    dispatch_fetch_view(s, mount_req.clone(), false, tx);
                }
            }
        })
        .on_unmount(move |_s: &mut State, tx: &mut Tx| {
            mcp_bridge::teardown(&unmount_web_key, Some(tx.clock()), Some(tx));
        })
        .child(inline_child);

    if !is_fullscreen {
        return inline_card;
    }

    let fk_backdrop = fullscreen_key.clone();
    let fk_esc = fullscreen_key.clone();
    let wk_backdrop = web_key_for(&meta.call_id);
    let wk_esc = web_key_for(&meta.call_id);

    let modal_body = render_frame_card(s, cx, ctx, &meta, status, true, dark, container_width);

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
                mcp_bridge::sync_host_context(&wk_esc, dark, DisplayMode::Inline, container_width);
                tx.instant();
                true
            } else {
                false
            }
        })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            s.ui.set_open(fk_backdrop.clone(), false);
            mcp_bridge::sync_host_context(&wk_backdrop, dark, DisplayMode::Inline, container_width);
            tx.instant();
        })
        .child(
            el().w_full()
                .max_w(1120.0)
                .h_full()
                .max_h(860.0)
                .on_press(|_s: &mut State, _tx: &mut Tx| {})
                .child(modal_body),
        );

    inline_card.portal(OVERLAY_MODALS, modal_overlay)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_entry(name: &str, input: Value, output: Option<Value>, meta: Value) -> Entry {
        Entry {
            id: "e1".to_owned(),
            seq: Some(1),
            ts_ms: 0,
            removed: false,
            kind: EntryKind::Tool {
                call_id: "call-1".to_owned(),
                name: name.to_owned(),
                input,
                output,
                status: ToolStatus::Done,
                started_ms: 0,
                ended_ms: Some(10),
                meta,
            },
        }
    }

    #[test]
    fn strip_null_fields_removes_nested_nulls_and_preserves_values() {
        let input = json!({
            "root": "r",
            "title": null,
            "elements": {
                "r": {
                    "type": "Card",
                    "props": { "heading": "Hi", "subtitle": null, "items": [1, null, { "a": 2, "b": null }] }
                }
            }
        });
        let cleaned = strip_null_fields(input);
        assert!(cleaned.get("title").is_none());
        let props = &cleaned["elements"]["r"]["props"];
        assert_eq!(props["heading"], json!("Hi"));
        assert!(props.get("subtitle").is_none());
        assert_eq!(props["items"][2], json!({ "a": 2 }));
    }

    #[test]
    fn extract_result_text_handles_mcp_content_array() {
        let val = json!({
            "content": [
                { "type": "text", "text": "line 1" },
                { "type": "image", "data": "..." },
                { "type": "text", "text": "line 2" }
            ]
        });
        assert_eq!(
            extract_result_text(&val).as_deref(),
            Some("line 1\nline 2")
        );
    }

    #[test]
    fn extract_json_render_payload_from_input_and_detects_excluded_components() {
        let ok_input = json!({
            "title": "Metrics",
            "spec": {
                "root": "card-1",
                "elements": {
                    "card-1": { "type": "Card", "props": { "title": "CPU", "extra": null } }
                }
            }
        });
        let payload = extract_json_render_payload(&ok_input, &None, None, None).unwrap();
        assert_eq!(payload.title.as_deref(), Some("Metrics"));
        assert!(payload.excluded_component.is_none());
        assert!(payload.spec["elements"]["card-1"]["props"].get("extra").is_none());

        let excluded_input = json!({
            "spec": {
                "root": "m1",
                "elements": {
                    "m1": { "type": "Model3D", "props": {} }
                }
            }
        });
        let blocked = extract_json_render_payload(&excluded_input, &None, None, None).unwrap();
        assert_eq!(blocked.excluded_component, Some("Model3D"));
    }

    #[test]
    fn extract_json_render_payload_repairs_streaming_partial_args() {
        let partial = r#"{"title":"Live","spec":{"root":"r","elements":{"r":{"type":"Text","props":{"text":"hel"#;
        let payload = extract_json_render_payload(&json!({}), &None, Some(partial), None).unwrap();
        assert_eq!(payload.title.as_deref(), Some("Live"));
        assert_eq!(payload.spec["root"], json!("r"));
    }

    #[test]
    fn parse_mcp_app_meta_distinguishes_remote_view_from_inline_stub() {
        let stub = tool_entry(
            "qartez__impact",
            json!({}),
            None,
            json!({ "mcp_app": true, "server": "qartez" }),
        );
        let stub_meta = parse_mcp_app_meta(&stub).unwrap();
        assert_eq!(stub_meta.server, "qartez");
        assert!(!stub_meta.has_remote_view());

        let remote = tool_entry(
            "viz__chart",
            json!({}),
            None,
            json!({
                "mcp_app": {
                    "server": "viz",
                    "resource_uri": "ui://viz/chart.html",
                    "html_sha256": "abc123",
                    "prefers_border": false,
                    "csp_domains_count": 2
                }
            }),
        );
        let remote_meta = parse_mcp_app_meta(&remote).unwrap();
        assert_eq!(remote_meta.server, "viz");
        assert!(remote_meta.has_remote_view());
        assert!(!remote_meta.prefers_border);
        assert_eq!(remote_meta.csp_domains_count, 2);
    }
}
