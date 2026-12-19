//! Sandboxed Deck HTML bridge, CSP policy, theme CSS injection, and guest message validation.
//!
//! Ported from `crates/desktop/ui/src/components/decks/deck-html-bridge.ts`.
//!
//! Security boundary for `SectionKind::Html` sections:
//! - Mounted inside a sandboxed `WebSurface` with strict offline CSP (`default-src 'none'`).
//! - Fixed-point quote-balanced HTML5 scanner strips `<base>`, `<noscript>`, and
//!   `<meta http-equiv=...>` from guest markup before assembly.
//! - Host-generated per-mount nonce authenticates every guest->host intent; untrusted keys
//!   (`__proto__`, `constructor`, `prototype`), excessive nesting/node count/byte sizes, and
//!   rate-limit bursts (`> 5` actions per `2000ms`) are rejected before touching RPCs.
//! - Exposes both `window.theuthDeck` (matching `deck-html-bridge.ts`) and
//!   `window.theuth.interact(action, args)` alias so both bridge conventions route identically
//!   to `DeckInteract`.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{Map, Value};

use crate::theme::Tok;

/// Locked iframe sandbox string matching `DECK_HTML_SANDBOX` in `deck-html-bridge.ts`.
/// Strictly `allow-scripts` only — never `allow-same-origin`, `allow-top-navigation`,
/// `allow-popups`, or `allow-forms`.
pub const DECK_HTML_SANDBOX: &str = "allow-scripts";

/// Strict zero-egress Content Security Policy matching `DECK_HTML_CSP`.
pub const DECK_HTML_CSP: &str = concat!(
    "default-src 'none'; ",
    "script-src 'unsafe-inline'; ",
    "style-src 'unsafe-inline'; ",
    "img-src data: blob:; ",
    "font-src data:; ",
    "media-src data: blob:; ",
    "connect-src 'none'; ",
    "frame-src 'none'; ",
    "object-src 'none'; ",
    "base-uri 'none'; ",
    "form-action 'none';",
);

/// Channel discriminator stamped on every host <-> guest message.
pub const DECK_BRIDGE_CHANNEL: &str = "theuth-deck";

pub const DECK_HTML_MIN_HEIGHT: f32 = 80.0;
pub const DECK_HTML_DEFAULT_HEIGHT: f32 = 240.0;
pub const DECK_HTML_MAX_HEIGHT: f32 = 1600.0;

pub const MAX_ACTION_ARGS_BYTES: usize = 16 * 1024;
pub const MAX_ACTION_ARGS_DEPTH: usize = 8;
pub const MAX_ACTION_ARGS_NODES: usize = 256;
pub const MAX_ACTION_NAME_LEN: usize = 64;
pub const MAX_REQUEST_ID_LEN: usize = 128;
pub const MAX_ERROR_MESSAGE_LEN: usize = 512;

pub const GUEST_ACTION_RATE_LIMIT: usize = 5;
pub const GUEST_ACTION_RATE_WINDOW_MS: f64 = 2_000.0;

/// Allowlisted CSS custom properties mirrored into the sandboxed Deck HTML document.
pub const DECK_HTML_THEME_VARS: &[&str] = &[
    "--background",
    "--foreground",
    "--card",
    "--card-foreground",
    "--muted",
    "--muted-foreground",
    "--border",
    "--accent",
    "--accent-foreground",
    "--primary",
    "--primary-foreground",
    "--destructive",
    "--layer-1",
    "--layer-2",
    "--layer-3",
    "--surface-panel",
    "--surface-overlay",
    "--surface-subtle",
    "--text-primary",
    "--text-secondary",
    "--text-muted",
    "--border-hairline",
    "--border-strong",
    "--chart-1",
    "--chart-2",
    "--chart-3",
    "--chart-4",
    "--chart-5",
    "--font-sans",
    "--font-mono",
    "--radius",
];

/// Frozen seam (`CONTRACT.md`): inline bootstrap bridge snippet injected into Deck HTML views.
///
/// Forwards `window.theuth.interact(action, args)` and `window.theuthDeck.*` messages to the
/// host webview bridge (`window.parent.postMessage`) over `DECK_BRIDGE_CHANNEL`.
pub const BRIDGE_BOOTSTRAP_JS: &str = r#"(function(){
  if (window.__theuthDeckBootstrap) return;
  window.__theuthDeckBootstrap = true;
  if (!window.theuth) window.theuth = {};
  if (typeof window.theuth.interact !== 'function') {
    window.theuth.interact = function(action, args) {
      if (window.theuthDeck && typeof window.theuthDeck.action === 'function') {
        return window.theuthDeck.action(action, args);
      }
      return Promise.reject(new Error('Deck bridge not initialized'));
    };
  }
})();"#;

/// Theme snapshot forwarded into a Deck HTML document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeckHtmlThemePayload {
    pub dark: bool,
    pub vars: BTreeMap<String, String>,
}

/// Host runtime status forwarded into a Deck HTML guest.
#[derive(Clone, Debug, PartialEq)]
pub struct DeckHtmlStatusPayload {
    pub state: String,
    pub stale: bool,
    pub run_epoch: u64,
    pub last_ok_at: Option<String>,
    pub interactive: bool,
    pub pinned: bool,
}

impl DeckHtmlStatusPayload {
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "state": self.state,
            "stale": self.stale,
            "runEpoch": self.run_epoch,
            "lastOkAt": self.last_ok_at,
            "interactive": self.interactive,
            "pinned": self.pinned,
        })
    }
}

/// Validated guest -> host intents accepted from a Deck HTML `WebSurface`.
#[derive(Clone, Debug, PartialEq)]
pub enum DeckGuestIntent {
    Ready,
    Height {
        height: f32,
    },
    Action {
        request_id: String,
        action: String,
        args: Value,
    },
    Open {
        href: String,
    },
    Error {
        message: String,
    },
    Snapshot {
        request_id: String,
        png_base64: Option<String>,
        svg: Option<String>,
        width: Option<u32>,
        height: Option<u32>,
        error: Option<String>,
    },
}

/// Per-section guest action rate limiter: at most `GUEST_ACTION_RATE_LIMIT` actions per
/// `GUEST_ACTION_RATE_WINDOW_MS`.
#[derive(Clone, Debug, Default)]
pub struct GuestActionRateLimiter {
    timestamps_ms: VecDeque<f64>,
}

impl GuestActionRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if the action is allowed at `now_ms`, recording the call; `false` if
    /// rate-limited.
    pub fn allow(&mut self, now_ms: f64) -> bool {
        while let Some(&front) = self.timestamps_ms.front() {
            if now_ms - front >= GUEST_ACTION_RATE_WINDOW_MS {
                self.timestamps_ms.pop_front();
            } else {
                break;
            }
        }
        if self.timestamps_ms.len() >= GUEST_ACTION_RATE_LIMIT {
            return false;
        }
        self.timestamps_ms.push_back(now_ms);
        true
    }

    pub fn reset(&mut self) {
        self.timestamps_ms.clear();
    }
}

/// Format a `rune::Color` as a CSS `rgba(...)` string safe for CSS custom properties.
fn color_css(c: rune::Color) -> String {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    if (c.a - 1.0).abs() < 0.004 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("rgba({r}, {g}, {b}, {:.3})", c.a.clamp(0.0, 1.0))
    }
}

/// Build the allowlisted theme CSS custom property map from the active Rune [`Tok`].
pub fn theme_vars_for_tok(t: &Tok, dark: bool) -> DeckHtmlThemePayload {
    let mut raw = BTreeMap::new();
    raw.insert("--background".into(), color_css(t.background));
    raw.insert("--foreground".into(), color_css(t.foreground));
    raw.insert("--card".into(), color_css(t.card));
    raw.insert("--card-foreground".into(), color_css(t.card_foreground));
    raw.insert("--muted".into(), color_css(t.muted));
    raw.insert("--muted-foreground".into(), color_css(t.muted_foreground));
    raw.insert("--border".into(), color_css(t.border));
    raw.insert("--accent".into(), color_css(t.accent));
    raw.insert("--accent-foreground".into(), color_css(t.accent_foreground));
    raw.insert("--primary".into(), color_css(t.primary));
    raw.insert("--primary-foreground".into(), color_css(t.primary_foreground));
    raw.insert("--destructive".into(), color_css(t.destructive));
    raw.insert("--layer-1".into(), color_css(t.layer_1));
    raw.insert("--layer-2".into(), color_css(t.layer_2));
    raw.insert("--layer-3".into(), color_css(t.layer_3));
    raw.insert("--surface-panel".into(), color_css(t.bg_layer_1));
    raw.insert("--surface-overlay".into(), color_css(t.bg_elevated));
    raw.insert("--surface-subtle".into(), color_css(t.bg_layer_2));
    raw.insert("--text-primary".into(), color_css(t.fg_primary));
    raw.insert("--text-secondary".into(), color_css(t.fg_secondary));
    raw.insert("--text-muted".into(), color_css(t.fg_tertiary));
    raw.insert("--border-hairline".into(), color_css(t.border_subtle));
    raw.insert("--border-strong".into(), color_css(t.border_strong));
    raw.insert("--chart-1".into(), color_css(t.chart_1));
    raw.insert("--chart-2".into(), color_css(t.chart_2));
    raw.insert("--chart-3".into(), color_css(t.chart_3));
    raw.insert("--chart-4".into(), color_css(t.chart_4));
    raw.insert("--chart-5".into(), color_css(t.chart_5));
    raw.insert(
        "--font-sans".into(),
        "-apple-system, BlinkMacSystemFont, \"SF Pro Text\", Inter, system-ui, sans-serif".into(),
    );
    raw.insert(
        "--font-mono".into(),
        "ui-monospace, \"SF Mono\", Menlo, monospace".into(),
    );
    raw.insert("--radius".into(), "0.5rem".into());

    DeckHtmlThemePayload {
        dark,
        vars: sanitize_deck_theme_vars(&raw),
    }
}

/// Sanitize a CSS custom property value so it cannot break out of a `<style>` declaration block
/// or inject `url(...)` / `expression(...)` / `@import`.
fn sanitize_css_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return None;
    }
    if trimmed.contains([';', '{', '}', '<', '>', '\r', '\n', '\0']) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("url(") || lower.contains("expression(") || lower.contains("@import") {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Filter and sanitize a map of theme variables against [`DECK_HTML_THEME_VARS`].
pub fn sanitize_deck_theme_vars(input: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for &key in DECK_HTML_THEME_VARS {
        if let Some(raw) = input.get(key)
            && let Some(clean) = sanitize_css_value(raw)
        {
            out.insert(key.to_owned(), clean);
        }
    }
    out
}

/// Build the initial `<style id="theuth-deck-theme">` CSS block injected into the guest `<head>`.
pub fn build_deck_html_theme_css(theme: &DeckHtmlThemePayload) -> String {
    let mut decls = String::new();
    for (k, v) in &theme.vars {
        decls.push_str("  ");
        decls.push_str(k);
        decls.push_str(": ");
        decls.push_str(v);
        decls.push_str(";\n");
    }
    let scheme = if theme.dark { "dark" } else { "light" };
    format!(
        ":root {{\n  color-scheme: {scheme};\n{decls}}}\n\
         *, *::before, *::after {{ box-sizing: border-box; }}\n\
         html, body {{\n\
           margin: 0;\n\
           padding: 0;\n\
           background: transparent;\n\
           color: var(--foreground, inherit);\n\
           font-family: var(--font-sans, system-ui, -apple-system, sans-serif);\n\
           font-size: 13px;\n\
           line-height: 1.5;\n\
           -webkit-font-smoothing: antialiased;\n\
         }}\n\
         a {{ color: var(--primary, currentColor); }}\n"
    )
}

/// Clamp a guest-reported CSS height into `[DECK_HTML_MIN_HEIGHT, DECK_HTML_MAX_HEIGHT]`,
/// falling back to `fallback` (default [`DECK_HTML_DEFAULT_HEIGHT`]) for non-finite/non-positive
/// inputs.
pub fn clamp_deck_html_height(raw: Option<f64>, fallback: Option<f32>) -> f32 {
    let fb = fallback.unwrap_or(DECK_HTML_DEFAULT_HEIGHT);
    let Some(v) = raw else {
        return fb.clamp(DECK_HTML_MIN_HEIGHT, DECK_HTML_MAX_HEIGHT);
    };
    if !v.is_finite() || v <= 0.0 {
        return fb.clamp(DECK_HTML_MIN_HEIGHT, DECK_HTML_MAX_HEIGHT);
    }
    (v.ceil() as f32).clamp(DECK_HTML_MIN_HEIGHT, DECK_HTML_MAX_HEIGHT)
}

/// Check that a key is not a prototype-pollution trigger.
fn is_forbidden_key(k: &str) -> bool {
    matches!(k, "__proto__" | "constructor" | "prototype")
}

/// Validate and clone a plain JSON value for `action` args (enforcing depth, node count,
/// finite numbers, and forbidding `__proto__`/`constructor`/`prototype`).
fn validate_json_value(v: &Value, depth: usize, nodes: &mut usize) -> Result<Value, String> {
    if depth > MAX_ACTION_ARGS_DEPTH {
        return Err("args nesting exceeds maximum depth".into());
    }
    *nodes += 1;
    if *nodes > MAX_ACTION_ARGS_NODES {
        return Err("args exceeds maximum node count".into());
    }
    match v {
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(v.clone()),
        Value::Number(n) => {
            if n.as_f64().is_some_and(f64::is_finite) {
                Ok(Value::Number(n.clone()))
            } else {
                Err("args contains non-finite number".into())
            }
        }
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(validate_json_value(item, depth + 1, nodes)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, val) in map {
                if is_forbidden_key(k) {
                    return Err(format!("forbidden key '{k}' in args"));
                }
                out.insert(k.clone(), validate_json_value(val, depth + 1, nodes)?);
            }
            Ok(Value::Object(out))
        }
    }
}

fn validate_action_name(name: &str) -> bool {
    let len = name.len();
    if len == 0 || len > MAX_ACTION_NAME_LEN {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn validate_request_id(id: &str) -> bool {
    let len = id.len();
    if len == 0 || len > MAX_REQUEST_ID_LEN {
        return false;
    }
    id.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
}

/// Only allow `theuth://` deep links or `http(s)://` URLs with no control chars.
pub fn is_valid_guest_open_href(href: &str) -> bool {
    let trimmed = href.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return false;
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("theuth://")
        || lower.starts_with("https://")
        || lower.starts_with("http://")
}

/// Validate and parse a raw `WebEvent::Message(Value)` payload from a Deck HTML webview.
///
/// Mirrors `parseDeckGuestIntent` in `deck-html-bridge.ts`: verifies `channel`, `nonce`,
/// `kind`, field bounds, and JSON arg limits. Returns `None` for any malformed or spoofed
/// message.
pub fn parse_deck_guest_intent(raw: &Value, expected_nonce: &str) -> Option<DeckGuestIntent> {
    let obj = raw.as_object()?;
    if obj.get("channel").and_then(Value::as_str)? != DECK_BRIDGE_CHANNEL {
        return None;
    }
    if obj.get("nonce").and_then(Value::as_str)? != expected_nonce {
        return None;
    }
    let kind = obj.get("kind").and_then(Value::as_str)?;
    match kind {
        "ready" => Some(DeckGuestIntent::Ready),
        "height" => {
            let h = obj.get("height").and_then(Value::as_f64)?;
            if !h.is_finite() || h <= 0.0 {
                return None;
            }
            Some(DeckGuestIntent::Height {
                height: clamp_deck_html_height(Some(h), None),
            })
        }
        "action" => {
            let request_id = obj.get("requestId").and_then(Value::as_str)?;
            let action = obj.get("action").and_then(Value::as_str)?;
            if !validate_request_id(request_id) || !validate_action_name(action) {
                return None;
            }
            let raw_args = obj
                .get("args")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            let serialized = serde_json::to_string(&raw_args).ok()?;
            if serialized.len() > MAX_ACTION_ARGS_BYTES {
                return None;
            }
            let mut nodes = 0usize;
            let validated = validate_json_value(&raw_args, 0, &mut nodes).ok()?;
            Some(DeckGuestIntent::Action {
                request_id: request_id.to_owned(),
                action: action.to_owned(),
                args: validated,
            })
        }
        "open" => {
            let href = obj.get("href").and_then(Value::as_str)?;
            if !is_valid_guest_open_href(href) {
                return None;
            }
            Some(DeckGuestIntent::Open {
                href: href.trim().to_owned(),
            })
        }
        "error" => {
            let msg = obj.get("message").and_then(Value::as_str)?.trim();
            if msg.is_empty() {
                return None;
            }
            let clipped = if msg.len() > MAX_ERROR_MESSAGE_LEN {
                msg.chars().take(MAX_ERROR_MESSAGE_LEN).collect()
            } else {
                msg.to_owned()
            };
            Some(DeckGuestIntent::Error { message: clipped })
        }
        "snapshot" => {
            let request_id = obj.get("requestId").and_then(Value::as_str)?;
            if !validate_request_id(request_id) {
                return None;
            }
            let png_base64 = obj
                .get("pngBase64")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let svg = obj
                .get("svg")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let width = obj
                .get("width")
                .and_then(Value::as_u64)
                .map(|v| v.min(4096) as u32);
            let height = obj
                .get("height")
                .and_then(Value::as_u64)
                .map(|v| v.min(4096) as u32);
            let error = obj
                .get("error")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(MAX_ERROR_MESSAGE_LEN).collect());
            Some(DeckGuestIntent::Snapshot {
                request_id: request_id.to_owned(),
                png_base64,
                svg,
                width,
                height,
                error,
            })
        }
        _ => None,
    }
}

/// Strip dangerous tags (`<base>`, `<noscript>`, `<meta http-equiv=...>`) using a quote-balanced
/// HTML5 tag scanner run to a fixed point so split tags like `<ba<base>se>` cannot survive.
///
/// Mirrors `stripDangerousTags` in `deck-html-bridge.ts`.
pub fn strip_dangerous_tags(input: &str) -> String {
    let mut current = input.to_owned();
    for _ in 0..8 {
        let next = strip_dangerous_tags_once(&current);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn strip_dangerous_tags_once(html: &str) -> String {
    let bytes = html.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0usize;
    let mut in_noscript = false;

    while i < n {
        if bytes[i] != b'<' {
            let start = i;
            while i < n && bytes[i] != b'<' {
                i += 1;
            }
            if !in_noscript {
                out.push_str(&html[start..i]);
            }
            continue;
        }

        // Check for HTML comment `<!-- ... -->` so `<` inside comments doesn't confuse scanner.
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..]
                .find("-->")
                .map(|off| i + 4 + off + 3)
                .unwrap_or(n);
            if !in_noscript {
                out.push_str(&html[i..end]);
            }
            i = end;
            continue;
        }

        // Parse tag name: optional leading `/`, then ASCII tag letters.
        let mut p = i + 1;
        let is_closing = if p < n && bytes[p] == b'/' {
            p += 1;
            true
        } else {
            false
        };
        let name_start = p;
        while p < n && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'-') {
            p += 1;
        }
        if p == name_start {
            if !in_noscript {
                out.push('<');
            }
            i += 1;
            continue;
        }
        let tag_name = html[name_start..p].to_ascii_lowercase();

        // Advance to closing `>`, respecting quoted attribute values.
        let mut quote: Option<u8> = None;
        while p < n {
            let b = bytes[p];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                p += 1;
                break;
            }
            p += 1;
        }

        let tag_slice = &html[i..p];
        if tag_name == "noscript" {
            if is_closing {
                in_noscript = false;
            } else {
                in_noscript = true;
            }
            i = p;
            continue;
        }
        if in_noscript {
            i = p;
            continue;
        }
        if tag_name == "base" {
            i = p;
            continue;
        }
        if tag_name == "meta" && !is_closing {
            let lower_tag = tag_slice.to_ascii_lowercase();
            if lower_tag.contains("http-equiv") {
                i = p;
                continue;
            }
        }

        out.push_str(tag_slice);
        i = p;
    }

    out
}

/// Escape `</script` and `<!--` inside JSON literals embedded in an inline `<script>` tag.
fn safe_inline_js_json(val: &Value) -> String {
    serde_json::to_string(val)
        .unwrap_or_else(|_| "null".to_owned())
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// Build the full guest bridge script injected into `<head>` before any guest markup.
///
/// Mirrors `buildBridgeScriptSource` in `deck-html-bridge.ts`, including:
/// - `window.theuthDeck` (`data`, `status`, `theme`, `onData`, `onStatus`, `onTheme`, `action`,
///   `open`, `resize`, `reportError`)
/// - `window.theuth.interact(action, args)` alias forwarding straight into `theuthDeck.action`
/// - `ResizeObserver` + `MutationObserver` auto-sizing
/// - `window.error` & `unhandledrejection` forwarding to host error banner
/// - Snapshot capture handler (`kind: "snapshot"`) invoking `CAPTURE_FRAME_SNAPSHOT_JS`
pub fn build_bridge_script_source(
    nonce: &str,
    initial_data: Option<&Value>,
    initial_status: &DeckHtmlStatusPayload,
    initial_theme: &DeckHtmlThemePayload,
) -> String {
    let nonce_json = safe_inline_js_json(&Value::String(nonce.to_owned()));
    let channel_json = safe_inline_js_json(&Value::String(DECK_BRIDGE_CHANNEL.to_owned()));
    let data_json = safe_inline_js_json(initial_data.unwrap_or(&Value::Null));
    let status_json = safe_inline_js_json(&initial_status.to_json());
    let theme_json = safe_inline_js_json(&serde_json::json!({
        "dark": initial_theme.dark,
        "vars": initial_theme.vars,
    }));
    let snap_helper = crate::deck::html_snapshot::CAPTURE_FRAME_SNAPSHOT_JS;

    format!(
        r#"(function(){{
  "use strict";
  var CHANNEL = {channel_json};
  var NONCE = {nonce_json};
  var currentData = {data_json};
  var currentStatus = {status_json};
  var currentTheme = {theme_json};
  var dataListeners = [];
  var statusListeners = [];
  var themeListeners = [];
  var pendingActions = Object.create(null);
  var reqCounter = 0;

  function postHost(payload) {{
    try {{
      var msg = Object.assign({{}}, payload, {{ channel: CHANNEL, nonce: NONCE }});
      if (window.parent && window.parent !== window && typeof window.parent.postMessage === 'function') {{
        window.parent.postMessage(msg, '*');
      }} else if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.rune) {{
        window.webkit.messageHandlers.rune.postMessage(JSON.stringify(msg));
      }} else if (typeof window.postMessage === 'function') {{
        window.postMessage(msg, '*');
      }}
    }} catch (_e) {{}}
  }}

  function nextRequestId() {{
    reqCounter += 1;
    return 'req_' + Date.now().toString(36) + '_' + reqCounter.toString(36) + '_' + Math.random().toString(36).slice(2, 8);
  }}

  function measureHeight() {{
    try {{
      var body = document.body;
      var docEl = document.documentElement;
      if (!body || !docEl) return 0;
      var h = Math.max(
        body.scrollHeight || 0,
        body.offsetHeight || 0,
        docEl.scrollHeight || 0,
        docEl.offsetHeight || 0
      );
      return h;
    }} catch (_e) {{
      return 0;
    }}
  }}

  var lastReportedHeight = 0;
  var resizeTimer = null;
  function sendHeight(explicitHeight) {{
    var h = (typeof explicitHeight === 'number' && isFinite(explicitHeight) && explicitHeight > 0)
      ? Math.ceil(explicitHeight)
      : Math.ceil(measureHeight());
    if (h > 0 && h !== lastReportedHeight) {{
      lastReportedHeight = h;
      postHost({{ kind: 'height', height: h }});
    }}
  }}
  function scheduleHeight() {{
    if (resizeTimer) return;
    resizeTimer = setTimeout(function() {{
      resizeTimer = null;
      sendHeight();
    }}, 32);
  }}

  function applyTheme(theme) {{
    if (!theme || typeof theme !== 'object') return;
    currentTheme = theme;
    try {{
      var root = document.documentElement;
      root.style.colorScheme = theme.dark ? 'dark' : 'light';
      if (theme.dark) {{
        root.classList.add('dark');
        root.setAttribute('data-theme', 'dark');
      }} else {{
        root.classList.remove('dark');
        root.setAttribute('data-theme', 'light');
      }}
      var vars = theme.vars || {{}};
      var keys = Object.keys(vars);
      for (var i = 0; i < keys.length; i++) {{
        var k = keys[i];
        if (k.indexOf('--') === 0 && typeof vars[k] === 'string') {{
          root.style.setProperty(k, vars[k]);
        }}
      }}
    }} catch (_e) {{}}
    for (var j = 0; j < themeListeners.length; j++) {{
      try {{ themeListeners[j](currentTheme); }} catch (err) {{ reportError(err); }}
    }}
  }}

  function reportError(err) {{
    var msg = '';
    if (typeof err === 'string') msg = err;
    else if (err && typeof err.message === 'string') msg = err.message;
    else {{
      try {{ msg = String(err); }} catch (_e) {{ msg = 'Unknown error'; }}
    }}
    if (msg) {{
      postHost({{ kind: 'error', message: msg.slice(0, 512) }});
    }}
  }}

  {snap_helper}

  window.addEventListener('message', function(ev) {{
    var msg = ev && ev.data;
    if (!msg || typeof msg !== 'object') return;
    if (msg.channel !== CHANNEL || msg.nonce !== NONCE) return;

    if (msg.kind === 'data') {{
      currentData = msg.data;
      for (var i = 0; i < dataListeners.length; i++) {{
        try {{ dataListeners[i](currentData); }} catch (err) {{ reportError(err); }}
      }}
      scheduleHeight();
    }} else if (msg.kind === 'status') {{
      currentStatus = msg.status || currentStatus;
      for (var j = 0; j < statusListeners.length; j++) {{
        try {{ statusListeners[j](currentStatus); }} catch (err) {{ reportError(err); }}
      }}
    }} else if (msg.kind === 'theme') {{
      applyTheme(msg.theme);
    }} else if (msg.kind === 'action_result') {{
      var entry = pendingActions[msg.requestId];
      if (entry) {{
        delete pendingActions[msg.requestId];
        if (msg.ok) entry.resolve(msg.result);
        else entry.reject(new Error(msg.error || 'Action failed'));
      }}
    }} else if (msg.kind === 'snapshot') {{
      var reqId = typeof msg.requestId === 'string' ? msg.requestId : '';
      var opts = {{
        scale: typeof msg.scale === 'number' ? msg.scale : 2,
        maxSide: typeof msg.maxSide === 'number' ? msg.maxSide : 1400,
        background: typeof msg.background === 'string' ? msg.background : undefined
      }};
      Promise.resolve().then(function() {{
        return captureFrameSnapshot(opts);
      }}).then(function(res) {{
        postHost({{
          kind: 'snapshot',
          requestId: reqId,
          pngBase64: res && res.pngBase64 ? res.pngBase64 : null,
          svg: res && res.svg ? res.svg : null,
          width: res && typeof res.width === 'number' ? res.width : null,
          height: res && typeof res.height === 'number' ? res.height : null,
          error: res && res.error ? res.error : null
        }});
      }}).catch(function(err) {{
        postHost({{
          kind: 'snapshot',
          requestId: reqId,
          error: String(err && err.message ? err.message : err)
        }});
      }});
    }}
  }});

  window.addEventListener('error', function(ev) {{
    var msg = (ev && ev.message) || 'Uncaught script error';
    reportError(msg);
  }});
  window.addEventListener('unhandledrejection', function(ev) {{
    var reason = ev && ev.reason;
    reportError(reason && reason.message ? reason.message : String(reason || 'Unhandled promise rejection'));
  }});

  var api = Object.freeze({{
    get data() {{ return currentData; }},
    get status() {{ return currentStatus; }},
    get theme() {{ return currentTheme; }},
    onData: function(cb) {{
      if (typeof cb !== 'function') return function(){{}};
      dataListeners.push(cb);
      try {{ cb(currentData); }} catch (err) {{ reportError(err); }}
      return function() {{
        var idx = dataListeners.indexOf(cb);
        if (idx >= 0) dataListeners.splice(idx, 1);
      }};
    }},
    onStatus: function(cb) {{
      if (typeof cb !== 'function') return function(){{}};
      statusListeners.push(cb);
      try {{ cb(currentStatus); }} catch (err) {{ reportError(err); }}
      return function() {{
        var idx = statusListeners.indexOf(cb);
        if (idx >= 0) statusListeners.splice(idx, 1);
      }};
    }},
    onTheme: function(cb) {{
      if (typeof cb !== 'function') return function(){{}};
      themeListeners.push(cb);
      try {{ cb(currentTheme); }} catch (err) {{ reportError(err); }}
      return function() {{
        var idx = themeListeners.indexOf(cb);
        if (idx >= 0) themeListeners.splice(idx, 1);
      }};
    }},
    action: function(actionName, args) {{
      return new Promise(function(resolve, reject) {{
        var requestId = nextRequestId();
        pendingActions[requestId] = {{ resolve: resolve, reject: reject }};
        postHost({{
          kind: 'action',
          requestId: requestId,
          action: String(actionName || ''),
          args: (args && typeof args === 'object') ? args : {{}}
        }});
        setTimeout(function() {{
          if (pendingActions[requestId]) {{
            delete pendingActions[requestId];
            reject(new Error('Deck action timed out'));
          }}
        }}, 65000);
      }});
    }},
    open: function(href) {{
      postHost({{ kind: 'open', href: String(href || '') }});
    }},
    resize: function(height) {{
      sendHeight(height);
    }},
    reportError: function(message) {{
      reportError(message);
    }}
  }});

  Object.defineProperty(window, 'theuthDeck', {{
    value: api,
    writable: false,
    configurable: false
  }});
  if (!window.theuth) window.theuth = {{}};
  window.theuth.interact = function(actionName, args) {{
    return api.action(actionName, args);
  }};
  window.theuth.deck = api;

  function bootObservers() {{
    applyTheme(currentTheme);
    if (typeof ResizeObserver === 'function' && document.body) {{
      try {{
        var ro = new ResizeObserver(function() {{ scheduleHeight(); }});
        ro.observe(document.body);
      }} catch (_e) {{}}
    }}
    if (typeof MutationObserver === 'function' && document.body) {{
      try {{
        var mo = new MutationObserver(function() {{ scheduleHeight(); }});
        mo.observe(document.body, {{ childList: true, subtree: true, attributes: true }});
      }} catch (_e) {{}}
    }}
    postHost({{ kind: 'ready' }});
    sendHeight();
  }}

  if (document.readyState === 'loading') {{
    document.addEventListener('DOMContentLoaded', bootObservers, {{ once: true }});
  }} else {{
    bootObservers();
  }}
}})();"#
    )
}

/// Assemble the complete sandboxed HTML document for a Deck HTML section.
///
/// Mirrors `buildDeckHtmlDocument` in `deck-html-bridge.ts`:
/// - Injects `<meta charset="utf-8">` and the locked zero-egress `<meta http-equiv="Content-Security-Policy">`
/// - Injects `<style id="theuth-deck-theme">` with sanitized theme tokens
/// - Injects the host bridge `<script>` (with nonce + initial data/status/theme)
/// - Strips dangerous tags from guest markup (`<base>`, `<noscript>`, `<meta http-equiv=...>`)
/// - Supports both full HTML documents (`<!doctype>` / `<html`) and body fragments.
pub fn build_deck_html_document(
    content: &str,
    nonce: &str,
    initial_data: Option<&Value>,
    initial_status: &DeckHtmlStatusPayload,
    initial_theme: &DeckHtmlThemePayload,
) -> String {
    let cleaned = strip_dangerous_tags(content);
    let csp_attr = DECK_HTML_CSP.replace('"', "&quot;");
    let theme_css = build_deck_html_theme_css(initial_theme);
    let bridge_js = build_bridge_script_source(nonce, initial_data, initial_status, initial_theme);
    let head_prelude = format!(
        "<meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{csp_attr}\">\n\
         <style id=\"theuth-deck-theme\">{theme_css}</style>\n\
         <script>{bridge_js}</script>\n"
    );
    let html_class = if initial_theme.dark { " class=\"dark\" data-theme=\"dark\"" } else { " data-theme=\"light\"" };

    let trimmed_lower = cleaned.trim_start().to_ascii_lowercase();
    let is_full_doc =
        trimmed_lower.starts_with("<!doctype") || trimmed_lower.starts_with("<html");

    if is_full_doc {
        if let Some(pos) = find_tag_open_end(&cleaned, "head") {
            let mut out = String::with_capacity(cleaned.len() + head_prelude.len());
            out.push_str(&cleaned[..pos]);
            out.push_str(&head_prelude);
            out.push_str(&cleaned[pos..]);
            return out;
        }
        if let Some(pos) = find_tag_open_end(&cleaned, "html") {
            let mut out = String::with_capacity(cleaned.len() + head_prelude.len() + 16);
            out.push_str(&cleaned[..pos]);
            out.push_str("<head>");
            out.push_str(&head_prelude);
            out.push_str("</head>");
            out.push_str(&cleaned[pos..]);
            return out;
        }
    }

    format!(
        "<!doctype html>\n<html{html_class}>\n<head>\n{head_prelude}</head>\n<body>\n{cleaned}\n</body>\n</html>\n"
    )
}

/// Find the byte index immediately after the opening `<tag ...>` (case-insensitive).
fn find_tag_open_end(html: &str, tag: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let n = bytes.len();
    let tag_bytes = tag.as_bytes();
    let mut i = 0;
    while i < n {
        if bytes[i] == b'<' {
            let start = i + 1;
            if start + tag_bytes.len() <= n
                && html[start..start + tag_bytes.len()].eq_ignore_ascii_case(tag)
            {
                let after = start + tag_bytes.len();
                if after == n
                    || bytes[after].is_ascii_whitespace()
                    || bytes[after] == b'>'
                    || bytes[after] == b'/'
                {
                    let mut p = after;
                    let mut quote: Option<u8> = None;
                    while p < n {
                        let b = bytes[p];
                        if let Some(q) = quote {
                            if b == q {
                                quote = None;
                            }
                        } else if b == b'"' || b == b'\'' {
                            quote = Some(b);
                        } else if b == b'>' {
                            return Some(p + 1);
                        }
                        p += 1;
                    }
                }
            }
        }
        i += 1;
    }
    None
}
