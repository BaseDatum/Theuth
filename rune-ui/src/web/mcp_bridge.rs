//! SEP-1865 (`io.modelcontextprotocol/ui`, `2026-01-26`) JSON-RPC 2.0 host bridge for embedded
//! MCP App (`ui://`) views hosted inside [`crate::web::web_view`] (`WebSandbox::McpApp`).
//!
//! Port of:
//! - `crates/desktop/ui/src/lib/mcp-app-bridge.ts`
//! - `crates/desktop/ui/src/lib/page-theme.ts` (`mcpAppStyleVariables`)
//! - `crates/desktop/ui/src/lib/page-bootstrap.ts` (`sanitizeVariables`, `readSizeChanged`, `readOpenLink`)
//! - `crates/desktop/ui/src/lib/page-weight.ts` (`pageWeight`, `isHeavy`, `describeWeight`)
//! - `crates/desktop/ui/src/components/chat/HtmlPage.tsx` (`frameHeight`, `MIN_HEIGHT`, `MAX_HEIGHT`, `RESERVE`)
//!
//! Security invariants (matching `mcp-app-bridge.ts` / design 246 §2–§4 & §9 Q3):
//! - Only the v1 SEP-1865 allowlisted methods are accepted (`ui/initialize`, `ping`,
//!   `ui/notifications/initialized`, `ui/notifications/size-changed`, `notifications/message`,
//!   `ui/open-link`, `ui/request-display-mode`, `tools/call`, `resources/read`, and
//!   `ui/notifications/sandbox-proxy-ready`).
//! - `ui/message` and `ui/update-model-context` are omitted from `hostCapabilities` and rejected
//!   with JSON-RPC `-32601`.
//! - `ui/open-link` requires `^https?://` and opens externally via `Tx::open_url`.
//! - Host -> View notifications (`tool-input-partial`, `tool-input`, `tool-result`, `tool-cancelled`,
//!   `host-context-changed`) are strictly gated on `ui/notifications/initialized`.
//! - `tools/call` and `resources/read` proxy asynchronously to the engine via `s.rpc.call`
//!   (off the UI thread) and post JSON-RPC results/errors back through [`crate::web::web_post`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use rune::{Color, Tx};
use serde_json::{Map, Value, json};

use crate::app::State;
use crate::theme;
use crate::web::{WebEvent, web_post};
use crate::wire::{methods, types};

/// SEP-1865 protocol version advertised in `ui/initialize`.
pub const MCP_APPS_PROTOCOL_VERSION: &str = "2026-01-26";
/// Handshake deadline before falling back to unavailable UI (`McpAppFrame.tsx`: 10 s).
pub const HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
/// Grace period waiting for `ui/resource-teardown` reply (`mcp-app-bridge.ts`: 500 ms).
pub const TEARDOWN_GRACE_MS: u64 = 500;
/// Maximum retained error log lines per view (`page-bootstrap.ts`: 20).
pub const CONSOLE_MAX: usize = 20;
/// Maximum characters kept per error/console line (`page-bootstrap.ts`: 500).
pub const CONSOLE_CHARS: usize = 500;
/// Inline frame height bounds (`HtmlPage.tsx`).
pub const MIN_HEIGHT: f32 = 80.0;
pub const MAX_HEIGHT: f32 = 2000.0;
/// Reserved inline height before the view's first `size-changed` notification (`HtmlPage.tsx`).
pub const RESERVE_HEIGHT: f32 = 240.0;

const HOST_NAME: &str = "theuth";
const HOST_VERSION: &str = "2.46.0";
const FONT_MONO: &str =
    "\"SF Mono\", \"SFMono-Regular\", Menlo, Consolas, \"Liberation Mono\", monospace";
const FONT_SANS: &str = "ui-sans-serif, system-ui, sans-serif";

/// Heavy-page thresholds matching `crates/desktop/ui/src/lib/page-weight.ts`.
pub const HEAVY_FRAMES: usize = 2;
pub const HEAVY_FRAME_BYTES: usize = 64 * 1024;
pub const HEAVY_BYTES: usize = 512 * 1024;

/// SEP-1865 display mode supported by the desktop host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayMode {
    #[default]
    Inline,
    Fullscreen,
}

impl DisplayMode {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Fullscreen => "fullscreen",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "inline" => Some(Self::Inline),
            "fullscreen" => Some(Self::Fullscreen),
            _ => None,
        }
    }
}

/// SEP-1865 `CallToolResult` payload delivered in `ui/notifications/tool-result` and `tools/call` replies.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpAppToolResultPayload {
    pub content: Value,
    pub structured_content: Option<Value>,
    pub meta: Option<Value>,
    pub is_error: bool,
}

impl McpAppToolResultPayload {
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("content".to_owned(), self.content.clone());
        if let Some(sc) = &self.structured_content {
            obj.insert("structuredContent".to_owned(), sc.clone());
        }
        if let Some(m) = &self.meta {
            obj.insert("_meta".to_owned(), m.clone());
        }
        obj.insert("isError".to_owned(), Value::Bool(self.is_error));
        Value::Object(obj)
    }

    pub fn from_wire_result(res: &types::McpAppToolCallResult) -> Self {
        Self {
            content: res.content.clone(),
            structured_content: res.structured_content.clone(),
            meta: res.meta.clone(),
            is_error: res.is_error,
        }
    }

    pub fn from_wire_view(view: &types::McpAppView) -> Self {
        Self {
            content: view.content.clone(),
            structured_content: view.structured_content.clone(),
            meta: view.meta.clone(),
            is_error: view.is_error,
        }
    }
}

/// SEP-1865 `ReadResourceResult` payload returned for `resources/read`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct McpAppResourceResultPayload {
    pub contents: Vec<Value>,
}

impl McpAppResourceResultPayload {
    pub fn to_json(&self) -> Value {
        json!({ "contents": self.contents })
    }
}

/// Page weight estimate (`page-weight.ts`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PageWeight {
    pub bytes: usize,
    pub frames: usize,
}

pub fn page_weight(html: &str) -> PageWeight {
    let lower = html.to_ascii_lowercase();
    let frames = count_iframe_tag(&lower, "<iframe")
        + count_iframe_tag(&lower, "&lt;iframe")
        + count_iframe_tag(&lower, "&amp;lt;iframe");
    PageWeight {
        bytes: html.len(),
        frames,
    }
}

fn count_iframe_tag(haystack: &str, needle: &str) -> usize {
    let bytes = haystack.as_bytes();
    let mut count = 0;
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let after = start + pos + needle.len();
        let word_boundary = bytes
            .get(after)
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_');
        if word_boundary {
            count += 1;
        }
        start = after;
    }
    count
}

pub const fn is_heavy(w: PageWeight) -> bool {
    w.frames >= HEAVY_FRAMES
        || (w.frames >= 1 && w.bytes >= HEAVY_FRAME_BYTES)
        || w.bytes >= HEAVY_BYTES
}

pub fn describe_weight(w: PageWeight) -> String {
    let kb = ((w.bytes as f64 / 1024.0).round() as usize).max(1);
    if w.frames > 0 {
        let noun = if w.frames == 1 { "page" } else { "pages" };
        format!("{kb} KB, {} embedded {noun}", w.frames)
    } else {
        format!("{kb} KB")
    }
}

/// Inline frame height policy (`HtmlPage.tsx#frameHeight`):
/// reserve (`240`) before first report; clamped to `[80, cap ?? 2000]` after.
pub fn frame_height(report: Option<f32>, cap: Option<f32>) -> f32 {
    let agent = cap
        .filter(|c| c.is_finite())
        .map(|c| c.round().clamp(MIN_HEIGHT, MAX_HEIGHT));
    match report.filter(|h| h.is_finite() && *h > 0.0) {
        None => agent.unwrap_or(RESERVE_HEIGHT),
        Some(h) => h.ceil().clamp(MIN_HEIGHT, agent.unwrap_or(MAX_HEIGHT)),
    }
}

// ---------------------------------------------------------------------------
// CSP validation & `<meta http-equiv="Content-Security-Policy">` injection
// ---------------------------------------------------------------------------

/// Strict origin validator mirroring `validateCspDomain` in `mcp-app-bridge.ts`.
/// Accepts only `https://` or `wss://` origins (optional `*.` subdomain wildcard with >=2 base
/// labels, optional `:1..=65535` port, no path/query/fragment/injection chars).
pub fn validate_csp_domain(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 255 {
        return None;
    }
    let idx = raw.find("://")?;
    let scheme = raw[..idx + 3].to_ascii_lowercase();
    if scheme != "https://" && scheme != "wss://" {
        return None;
    }
    let rest = &raw[idx + 3..];
    if rest.is_empty() {
        return None;
    }

    let (host, port_part) = match rest.rfind(':') {
        Some(colon) => (&rest[..colon], Some(&rest[colon + 1..])),
        None => (rest, None),
    };

    if let Some(port_str) = port_part {
        if port_str.is_empty()
            || port_str.len() > 5
            || port_str.starts_with('0')
            || !port_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let port: u32 = port_str.parse().ok()?;
        if !(1..=65535).contains(&port) {
            return None;
        }
    }

    let domain = if let Some(stripped) = host.strip_prefix("*.") {
        // Wildcard must leave at least two DNS labels (rejects `*.com`).
        if stripped.split('.').count() < 2 {
            return None;
        }
        stripped
    } else {
        host
    };

    if domain.is_empty() {
        return None;
    }
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        let bytes = label.as_bytes();
        if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
            return None;
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return None;
        }
    }

    Some(format!("{scheme}{}", rest.to_ascii_lowercase()))
}

/// Filter and deduplicate a list of CSP origins while preserving declaration order.
pub fn clean_domains(list: Option<&[String]>) -> Vec<String> {
    let Some(items) = list else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        if let Some(valid) = validate_csp_domain(item)
            && !out.contains(&valid)
        {
            out.push(valid);
        }
    }
    out
}

/// Build the strict CSP policy string (`mcp-app-bridge.ts#buildMetaCsp`).
pub fn build_meta_csp(csp: Option<&types::McpAppCsp>) -> String {
    let res = clean_domains(csp.and_then(|c| c.resource_domains.as_deref()));
    let conn = clean_domains(csp.and_then(|c| c.connect_domains.as_deref()));
    let frm = clean_domains(csp.and_then(|c| c.frame_domains.as_deref()));
    let base = clean_domains(csp.and_then(|c| c.base_uri_domains.as_deref()));

    let ss = if res.is_empty() {
        "'self' 'unsafe-inline'".to_owned()
    } else {
        format!("'self' 'unsafe-inline' {}", res.join(" "))
    };
    let mm = if res.is_empty() {
        "'self' data:".to_owned()
    } else {
        format!("'self' data: {}", res.join(" "))
    };
    let connect = if conn.is_empty() {
        "'none'".to_owned()
    } else {
        conn.join(" ")
    };
    let frame = if frm.is_empty() {
        "'none'".to_owned()
    } else {
        frm.join(" ")
    };
    let base_uri = if base.is_empty() {
        "'none'".to_owned()
    } else {
        base.join(" ")
    };

    [
        "default-src 'none'".to_owned(),
        "object-src 'none'".to_owned(),
        "form-action 'none'".to_owned(),
        format!("script-src {ss}"),
        format!("style-src {ss}"),
        format!("img-src {mm}"),
        format!("font-src {mm}"),
        format!("media-src {mm}"),
        format!("connect-src {connect}"),
        format!("frame-src {frame}"),
        format!("base-uri {base_uri}"),
    ]
    .join("; ")
}

/// Inject `<meta http-equiv="Content-Security-Policy" ...>` into `html` (`mcp-app-bridge.ts#injectMetaCsp`).
pub fn inject_meta_csp(html: &str, csp: Option<&types::McpAppCsp>) -> String {
    let policy = build_meta_csp(csp).replace('"', "&quot;");
    let meta = format!(r#"<meta http-equiv="Content-Security-Policy" content="{policy}">"#);

    if let Some((_, end)) = find_open_tag(html, "head") {
        let mut out = String::with_capacity(html.len() + meta.len());
        out.push_str(&html[..end]);
        out.push_str(&meta);
        out.push_str(&html[end..]);
        return out;
    }
    if let Some((_, end)) = find_open_tag(html, "html") {
        let mut out = String::with_capacity(html.len() + meta.len() + 13);
        out.push_str(&html[..end]);
        out.push_str("<head>");
        out.push_str(&meta);
        out.push_str("</head>");
        out.push_str(&html[end..]);
        return out;
    }
    format!("<!doctype html><head>{meta}</head>{html}")
}

/// Case-insensitive search for `<tag\b[^>]*>`, returning `(start, end_exclusive)` byte offsets.
fn find_open_tag(html: &str, tag: &str) -> Option<(usize, usize)> {
    let lower = html.to_ascii_lowercase();
    let needle = format!("<{tag}");
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(&needle) {
        let start = from + rel;
        let after_name = start + needle.len();
        let valid_boundary = bytes
            .get(after_name)
            .is_some_and(|b| *b == b'>' || b.is_ascii_whitespace() || *b == b'/');
        if valid_boundary && let Some(gt_rel) = lower[after_name..].find('>') {
            return Some((start, after_name + gt_rel + 1));
        }
        from = after_name;
    }
    None
}

// ---------------------------------------------------------------------------
// SEP-1865 theme variables & sanitization (`page-theme.ts` + `page-bootstrap.ts`)
// ---------------------------------------------------------------------------

fn color_to_css(c: Color) -> String {
    let hex = c.hex();
    if let Some(rgb) = hex.strip_suffix("ff") {
        rgb.to_owned()
    } else {
        hex
    }
}

fn is_valid_css_var_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("--") else {
        return false;
    };
    !rest.is_empty()
        && rest
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whitelist CSS custom property names (`^--[a-z0-9-]+$`) and strip `;{}<>` (`page-bootstrap.ts`).
pub fn sanitize_variables(vars: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (k, v) in vars {
        if !is_valid_css_var_name(k) {
            continue;
        }
        let raw = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        let cleaned: String = raw
            .chars()
            .filter(|c| !matches!(c, ';' | '{' | '}' | '<' | '>'))
            .collect();
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            out.insert(k.clone(), Value::String(trimmed.to_owned()));
        }
    }
    out
}

/// Build the 49 SEP-1865 `McpUiStyleVariables` using CSS `light-dark(<light>, <dark>)`,
/// derived strictly from `crate::theme::{light, dark}` (port of `page-theme.ts#mcpAppStyleVariables`).
pub fn mcp_app_style_variables() -> Map<String, Value> {
    let l = theme::light();
    let d = theme::dark();
    let ld = |lc: Color, dc: Color| -> Value {
        Value::String(format!("light-dark({}, {})", color_to_css(lc), color_to_css(dc)))
    };

    let mut raw = Map::new();
    raw.insert("--color-background-primary".into(), ld(l.background, d.background));
    raw.insert("--color-background-secondary".into(), ld(l.card, d.card));
    raw.insert("--color-background-tertiary".into(), ld(l.muted, d.muted));
    raw.insert("--color-background-inverse".into(), ld(l.primary, d.primary));
    raw.insert("--color-background-ghost".into(), Value::String("transparent".into()));
    raw.insert(
        "--color-background-info".into(),
        ld(l.status_warning_bg, d.status_warning_bg),
    );
    raw.insert(
        "--color-background-danger".into(),
        ld(l.status_danger_bg, d.status_danger_bg),
    );
    raw.insert(
        "--color-background-success".into(),
        ld(l.status_success_fg, d.status_success_fg),
    );
    raw.insert(
        "--color-background-warning".into(),
        ld(l.status_warning_bg, d.status_warning_bg),
    );
    raw.insert("--color-background-disabled".into(), ld(l.muted, d.muted));

    raw.insert("--color-text-primary".into(), ld(l.foreground, d.foreground));
    raw.insert(
        "--color-text-secondary".into(),
        ld(l.muted_foreground, d.muted_foreground),
    );
    raw.insert(
        "--color-text-tertiary".into(),
        ld(l.muted_foreground, d.muted_foreground),
    );
    raw.insert(
        "--color-text-inverse".into(),
        ld(l.primary_foreground, d.primary_foreground),
    );
    raw.insert(
        "--color-text-info".into(),
        ld(l.status_info_fg, d.status_info_fg),
    );
    raw.insert(
        "--color-text-danger".into(),
        ld(l.status_danger_fg, d.status_danger_fg),
    );
    raw.insert(
        "--color-text-success".into(),
        ld(l.status_success_fg, d.status_success_fg),
    );
    raw.insert(
        "--color-text-warning".into(),
        ld(l.status_warning_fg, d.status_warning_fg),
    );
    raw.insert(
        "--color-text-disabled".into(),
        ld(l.muted_foreground, d.muted_foreground),
    );
    raw.insert(
        "--color-text-ghost".into(),
        ld(l.muted_foreground, d.muted_foreground),
    );

    raw.insert("--color-border-primary".into(), ld(l.border, d.border));
    raw.insert("--color-border-secondary".into(), ld(l.input, d.input));
    raw.insert("--color-border-tertiary".into(), ld(l.muted, d.muted));
    raw.insert("--color-border-inverse".into(), ld(l.primary, d.primary));
    raw.insert(
        "--color-border-info".into(),
        ld(l.status_info_fg, d.status_info_fg),
    );
    raw.insert(
        "--color-border-danger".into(),
        ld(l.status_danger_fg, d.status_danger_fg),
    );
    raw.insert(
        "--color-border-success".into(),
        ld(l.status_success_fg, d.status_success_fg),
    );
    raw.insert(
        "--color-border-warning".into(),
        ld(l.status_warning_fg, d.status_warning_fg),
    );
    raw.insert("--color-border-disabled".into(), ld(l.border, d.border));
    raw.insert("--color-border-ghost".into(), Value::String("transparent".into()));

    raw.insert("--color-ring-primary".into(), ld(l.ring, d.ring));
    raw.insert("--color-ring-secondary".into(), ld(l.border, d.border));
    raw.insert(
        "--color-ring-inverse".into(),
        ld(l.primary_foreground, d.primary_foreground),
    );
    raw.insert(
        "--color-ring-info".into(),
        ld(l.status_info_fg, d.status_info_fg),
    );
    raw.insert(
        "--color-ring-danger".into(),
        ld(l.status_danger_fg, d.status_danger_fg),
    );
    raw.insert(
        "--color-ring-success".into(),
        ld(l.status_success_fg, d.status_success_fg),
    );
    raw.insert(
        "--color-ring-warning".into(),
        ld(l.status_warning_fg, d.status_warning_fg),
    );

    let radius_rem = l.radius / 16.0;
    raw.insert("--font-sans".into(), Value::String(FONT_SANS.into()));
    raw.insert("--font-mono".into(), Value::String(FONT_MONO.into()));
    raw.insert("--border-radius-xs".into(), Value::String("0.25rem".into()));
    raw.insert("--border-radius-sm".into(), Value::String("0.5rem".into()));
    raw.insert(
        "--border-radius-md".into(),
        Value::String(format!("{radius_rem}rem")),
    );
    raw.insert("--border-radius-lg".into(), Value::String("1rem".into()));
    raw.insert("--border-radius-xl".into(), Value::String("1.25rem".into()));
    raw.insert("--border-radius-full".into(), Value::String("9999px".into()));
    raw.insert(
        "--shadow-hairline".into(),
        Value::String("0 1px 0 0 rgba(0, 0, 0, 0.06)".into()),
    );
    raw.insert(
        "--shadow-sm".into(),
        Value::String("0 1px 2px 0 rgba(0, 0, 0, 0.08)".into()),
    );
    raw.insert(
        "--shadow-md".into(),
        Value::String("0 4px 12px -2px rgba(0, 0, 0, 0.14)".into()),
    );
    raw.insert(
        "--shadow-lg".into(),
        Value::String("0 10px 24px -4px rgba(0, 0, 0, 0.22)".into()),
    );

    sanitize_variables(&raw)
}

fn cached_style_variables() -> &'static Map<String, Value> {
    static VARS: OnceLock<Map<String, Value>> = OnceLock::new();
    VARS.get_or_init(mcp_app_style_variables)
}

// ---------------------------------------------------------------------------
// System locale & timezone (non-blocking, cached)
// ---------------------------------------------------------------------------

fn detect_locale() -> &'static str {
    static LOCALE: OnceLock<String> = OnceLock::new();
    LOCALE.get_or_init(|| {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(raw) = std::env::var(var) {
                let base = raw
                    .split(['.', '@'])
                    .next()
                    .unwrap_or("")
                    .trim();
                if !base.is_empty() && !base.eq_ignore_ascii_case("C") && !base.eq_ignore_ascii_case("POSIX") {
                    return base.replace('_', "-");
                }
            }
        }
        "en-US".to_owned()
    })
}

static CACHED_TIMEZONE: OnceLock<String> = OnceLock::new();

/// Prime the cached IANA timezone off the UI thread (safe to call multiple times).
pub fn init_system_metadata() {
    let _ = detect_locale();
    if CACHED_TIMEZONE.get().is_some() {
        return;
    }
    if let Ok(tz) = std::env::var("TZ") {
        let trimmed = tz.trim().trim_start_matches(':');
        if !trimmed.is_empty() {
            let _ = CACHED_TIMEZONE.set(trimmed.to_owned());
            return;
        }
    }
    let _ = std::thread::Builder::new()
        .name("mcp-bridge-tz".into())
        .spawn(|| {
            let resolved = resolve_system_timezone().unwrap_or_else(|| "UTC".to_owned());
            let _ = CACHED_TIMEZONE.set(resolved);
        });
}

fn resolve_system_timezone() -> Option<String> {
    #[cfg(unix)]
    {
        let link = std::fs::read_link("/etc/localtime").ok()?;
        let s = link.to_string_lossy();
        if let Some((_, after)) = s.split_once("zoneinfo/") {
            let cleaned = after.trim().trim_start_matches('/');
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

fn detect_time_zone() -> &'static str {
    if let Some(tz) = CACHED_TIMEZONE.get() {
        return tz.as_str();
    }
    if let Ok(tz) = std::env::var("TZ") {
        let trimmed = tz.trim().trim_start_matches(':');
        if !trimmed.is_empty() {
            let _ = CACHED_TIMEZONE.set(trimmed.to_owned());
            return CACHED_TIMEZONE.get().map(String::as_str).unwrap_or("UTC");
        }
    }
    "UTC"
}

// ---------------------------------------------------------------------------
// Partial JSON repair (`mcp-app-bridge.ts#repairPartialToolArgs`)
// ---------------------------------------------------------------------------

/// Best-effort repair of truncated streaming JSON tool arguments into a JSON object.
pub fn repair_partial_tool_args(raw: &str) -> Option<Map<String, Value>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed) {
        return Some(map);
    }
    let repaired = repair_truncated_json(trimmed);
    match serde_json::from_str::<Value>(&repaired) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn repair_truncated_json(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let mut stack: Vec<char> = Vec::new();
    let mut in_string = false;
    let mut escape = false;

    for ch in src.chars() {
        out.push(ch);
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => stack.push('}'),
            '[' => stack.push(']'),
            '}' | ']' => {
                if stack.last() == Some(&ch) {
                    stack.pop();
                }
            }
            _ => {}
        }
    }

    if in_string {
        if escape {
            out.pop();
        }
        out.push('"');
    }

    // Trim trailing whitespace/commas/colons and dangling object keys without values.
    loop {
        let trimmed_len = out.trim_end().len();
        out.truncate(trimmed_len);
        if out.ends_with(',') {
            out.pop();
            continue;
        }
        if out.ends_with(':') {
            // Drop trailing `"key":` inside an object.
            out.pop();
            let t = out.trim_end().len();
            out.truncate(t);
            if out.ends_with('"') {
                // Walk back to the matching opening quote of that key.
                out.pop();
                while let Some(c) = out.pop() {
                    if c == '"' {
                        let backslashes = out.chars().rev().take_while(|x| *x == '\\').count();
                        if backslashes % 2 == 0 {
                            break;
                        }
                    }
                }
            }
            continue;
        }
        break;
    }

    // Drop a dangling partial key `"foo` right after `{` or `,` inside an object.
    if stack.last() == Some(&'}') && out.ends_with('"') {
        // Test whether closing right now parses; if not and last token is a bare key string, strip it.
        let mut probe = out.clone();
        for &close in stack.iter().rev() {
            probe.push(close);
        }
        if serde_json::from_str::<Value>(&probe).is_err() {
            let mut stripped = out.clone();
            stripped.pop();
            while let Some(c) = stripped.pop() {
                if c == '"' {
                    let backslashes = stripped.chars().rev().take_while(|x| *x == '\\').count();
                    if backslashes % 2 == 0 {
                        break;
                    }
                }
            }
            let t = stripped.trim_end().len();
            stripped.truncate(t);
            if stripped.ends_with(',') {
                stripped.pop();
            }
            out = stripped;
        }
    }

    for &close in stack.iter().rev() {
        out.push(close);
    }
    out
}

// ---------------------------------------------------------------------------
// JSON-RPC 2.0 helpers (`page-bootstrap.ts` + `mcp-app-bridge.ts`)
// ---------------------------------------------------------------------------

pub fn is_http_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_rpc_id(v: Option<&Value>) -> bool {
    match v {
        Some(Value::String(_)) => true,
        Some(Value::Number(n)) => n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    }
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        }
    })
}

fn empty_result(id: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {},
    })
}

/// `ui/notifications/size-changed` -> finite positive height (`page-bootstrap.ts#readSizeChanged`).
pub fn read_size_changed(data: &Value) -> Option<f32> {
    let obj = data.as_object()?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || obj.get("method").and_then(Value::as_str) != Some("ui/notifications/size-changed")
    {
        return None;
    }
    let h = obj
        .get("params")
        .and_then(|p| p.get("height"))
        .and_then(Value::as_f64)?;
    if h.is_finite() && h > 0.0 {
        Some(h as f32)
    } else {
        None
    }
}

/// `ui/open-link` -> `(id, url)` for `http://` or `https://` only (`page-bootstrap.ts#readOpenLink`).
pub fn read_open_link(data: &Value) -> Option<(Value, String)> {
    let obj = data.as_object()?;
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || obj.get("method").and_then(Value::as_str) != Some("ui/open-link")
    {
        return None;
    }
    let id = obj.get("id")?;
    if !is_rpc_id(Some(id)) {
        return None;
    }
    let url = obj
        .get("params")
        .and_then(|p| p.get("url"))
        .and_then(Value::as_str)?;
    if is_http_url(url) {
        Some((id.clone(), url.to_owned()))
    } else {
        None
    }
}

fn is_error_log_level(level: &str) -> bool {
    matches!(level, "error" | "critical" | "alert" | "emergency")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        s.chars().take(max_chars).collect()
    }
}

fn format_log_data(data: &Value) -> String {
    match data {
        Value::String(s) => truncate_chars(s, CONSOLE_CHARS),
        Value::Null => String::new(),
        other => {
            let serialized = serde_json::to_string(other).unwrap_or_default();
            truncate_chars(&serialized, CONSOLE_CHARS)
        }
    }
}

// ---------------------------------------------------------------------------
// Bridge session state & registry
// ---------------------------------------------------------------------------

/// Configuration passed when creating or updating a hosted MCP App bridge session.
#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub web_key: String,
    pub session_id: String,
    pub call_id: String,
    pub tool_name: String,
    pub csp: types::McpAppCsp,
    pub strict_offline: bool,
    pub html: String,
    pub html_sha256: String,
    pub dark: bool,
    pub display_mode: DisplayMode,
    pub container_width: f32,
    pub allow_open_link: bool,
}

/// Read-only snapshot of a bridge session for `mcp_app_card::view`.
#[derive(Clone, Debug, Default)]
pub struct BridgeSnapshot {
    pub initialize_seen: bool,
    pub initialized: bool,
    pub display_mode: DisplayMode,
    pub height: Option<f32>,
    pub errors: Vec<String>,
    pub timed_out: bool,
    pub unavailable_reason: Option<String>,
}

struct BridgeSession {
    web_key: String,
    session_id: String,
    call_id: String,
    tool_name: String,
    csp: types::McpAppCsp,
    strict_offline: bool,
    html: String,
    html_sha256: String,
    dark: bool,
    display_mode: DisplayMode,
    container_width: f32,
    allow_open_link: bool,

    initialize_seen: bool,
    initialized: bool,
    input_delivered: bool,
    last_partial_raw: Option<String>,
    last_result_sent: Option<Value>,
    cancelled_sent: Option<String>,
    queued: VecDeque<Value>,
    height: Option<f32>,
    errors: Vec<String>,
    timed_out: bool,
    unavailable_reason: Option<String>,

    /// Last host-context tuple sent after initialization to avoid redundant posts.
    last_sent_context: Option<(bool, DisplayMode, i64)>,

    /// Monotonic clock deadline (seconds) for the 10 s `ui/initialize` handshake timeout.
    handshake_deadline: Option<f64>,
    /// Pending `ui/resource-teardown` request id and its 500 ms grace deadline.
    pending_teardown_id: Option<String>,
    teardown_deadline: Option<f64>,
}

impl BridgeSession {
    fn new(cfg: BridgeConfig, remembered_height: Option<f32>, now_s: Option<f64>) -> Self {
        let handshake_deadline = Some(
            now_s
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n + (HANDSHAKE_TIMEOUT_MS as f64) / 1000.0)
                .unwrap_or(-1.0),
        );
        Self {
            web_key: cfg.web_key,
            session_id: cfg.session_id,
            call_id: cfg.call_id,
            tool_name: cfg.tool_name,
            csp: cfg.csp,
            strict_offline: cfg.strict_offline,
            html: cfg.html,
            html_sha256: cfg.html_sha256,
            dark: cfg.dark,
            display_mode: cfg.display_mode,
            container_width: if cfg.container_width > 0.0 {
                cfg.container_width
            } else {
                720.0
            },
            allow_open_link: cfg.allow_open_link,
            initialize_seen: false,
            initialized: false,
            input_delivered: false,
            last_partial_raw: None,
            last_result_sent: None,
            cancelled_sent: None,
            queued: VecDeque::new(),
            height: remembered_height,
            errors: Vec::new(),
            timed_out: false,
            unavailable_reason: None,
            last_sent_context: None,
            handshake_deadline,
            pending_teardown_id: None,
            teardown_deadline: None,
        }
    }

    fn effective_csp(&self) -> types::McpAppCsp {
        if self.strict_offline {
            types::McpAppCsp::default()
        } else {
            self.csp.clone()
        }
    }

    fn build_host_context(&self) -> Value {
        let width = self.container_width.round().max(1.0) as i64;
        let mut dims = Map::new();
        dims.insert("width".to_owned(), Value::from(width));
        if self.display_mode != DisplayMode::Fullscreen {
            dims.insert("maxHeight".to_owned(), Value::from(MAX_HEIGHT as i64));
        }
        json!({
            "toolInfo": {
                "id": self.call_id,
                "tool": {
                    "name": self.tool_name,
                    "inputSchema": {},
                },
            },
            "theme": if self.dark { "dark" } else { "light" },
            "styles": {
                "variables": cached_style_variables(),
            },
            "displayMode": self.display_mode.as_str(),
            "availableDisplayModes": ["inline", "fullscreen"],
            "containerDimensions": Value::Object(dims),
            "locale": detect_locale(),
            "timeZone": detect_time_zone(),
            "platform": "desktop",
            "deviceCapabilities": {
                "touch": false,
                "hover": true,
            },
        })
    }

    fn build_initialize_result(&self) -> Value {
        let csp = self.effective_csp();
        let connect_domains = clean_domains(csp.connect_domains.as_deref());
        let resource_domains = clean_domains(csp.resource_domains.as_deref());
        let frame_domains = clean_domains(csp.frame_domains.as_deref());
        let base_uri_domains = clean_domains(csp.base_uri_domains.as_deref());

        let mut csp_obj = Map::new();
        csp_obj.insert("connectDomains".to_owned(), json!(connect_domains));
        csp_obj.insert("resourceDomains".to_owned(), json!(resource_domains));
        if !frame_domains.is_empty() {
            csp_obj.insert("frameDomains".to_owned(), json!(frame_domains));
        }
        if !base_uri_domains.is_empty() {
            csp_obj.insert("baseUriDomains".to_owned(), json!(base_uri_domains));
        }

        // Security invariant (design 246 §9 Q3): `message` and `updateModelContext` are omitted.
        json!({
            "protocolVersion": MCP_APPS_PROTOCOL_VERSION,
            "hostInfo": {
                "name": HOST_NAME,
                "version": HOST_VERSION,
            },
            "hostCapabilities": {
                "openLinks": {},
                "serverTools": { "listChanged": false },
                "serverResources": { "listChanged": false },
                "logging": {},
                "sandbox": {
                    "csp": Value::Object(csp_obj),
                },
            },
            "hostContext": self.build_host_context(),
        })
    }

    fn build_sandbox_resource_ready(&self) -> Value {
        let csp = self.effective_csp();
        json!({
            "jsonrpc": "2.0",
            "method": "ui/notifications/sandbox-resource-ready",
            "params": {
                "html": self.html,
                "csp": {
                    "connectDomains": clean_domains(csp.connect_domains.as_deref()),
                    "resourceDomains": clean_domains(csp.resource_domains.as_deref()),
                    "frameDomains": clean_domains(csp.frame_domains.as_deref()),
                    "baseUriDomains": clean_domains(csp.base_uri_domains.as_deref()),
                },
            },
        })
    }

    fn send_or_queue(&mut self, msg: Value) -> Option<Value> {
        if self.initialized {
            Some(msg)
        } else {
            self.queued.push_back(msg);
            None
        }
    }

    fn push_error(&mut self, line: String) -> bool {
        let trimmed = truncate_chars(&line, CONSOLE_CHARS);
        if trimmed.is_empty() || self.errors.len() >= CONSOLE_MAX {
            return false;
        }
        self.errors.push(trimmed);
        true
    }

    fn snapshot(&self) -> BridgeSnapshot {
        BridgeSnapshot {
            initialize_seen: self.initialize_seen,
            initialized: self.initialized,
            display_mode: self.display_mode,
            height: self.height,
            errors: self.errors.clone(),
            timed_out: self.timed_out,
            unavailable_reason: self.unavailable_reason.clone(),
        }
    }
}

#[derive(Default)]
struct BridgeRegistry {
    sessions: HashMap<String, BridgeSession>,
    /// Last measured height per `call_id`, so remounts start at the measured height (`McpAppFrame.tsx`).
    reported_heights: HashMap<String, f32>,
}

fn registry() -> &'static Mutex<BridgeRegistry> {
    static REG: OnceLock<Mutex<BridgeRegistry>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(BridgeRegistry::default()))
}

static HOST_REQ_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_teardown_id() -> String {
    let seq = HOST_REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("theuth-teardown-{seq}")
}

/// Last remembered height for `call_id` (survives unmount/remount across scroll).
pub fn reported_height(call_id: &str) -> Option<f32> {
    registry()
        .lock()
        .ok()
        .and_then(|g| g.reported_heights.get(call_id).copied())
}

/// Record a measured height for `call_id`.
pub fn remember_height(call_id: &str, height: f32) {
    if !height.is_finite() || height <= 0.0 {
        return;
    }
    if let Ok(mut g) = registry().lock() {
        g.reported_heights.insert(call_id.to_owned(), height);
    }
}

/// Create or update the bridge session for `cfg.web_key`.
///
/// Returns `true` when a brand-new session was created (or reset because `html_sha256` changed),
/// signalling the caller to enqueue initial `tool-input` / `tool-result` notifications.
pub fn ensure_session(cfg: BridgeConfig, now_s: Option<f64>) -> bool {
    init_system_metadata();
    let Ok(mut g) = registry().lock() else {
        return false;
    };
    let remembered = g.reported_heights.get(&cfg.call_id).copied();
    let needs_new = match g.sessions.get(&cfg.web_key) {
        None => true,
        Some(existing) => {
            existing.html_sha256 != cfg.html_sha256 || existing.pending_teardown_id.is_some()
        }
    };
    if needs_new {
        let key = cfg.web_key.clone();
        g.sessions
            .insert(key, BridgeSession::new(cfg, remembered, now_s));
        true
    } else if let Some(sess) = g.sessions.get_mut(&cfg.web_key) {
        sess.session_id = cfg.session_id;
        sess.tool_name = cfg.tool_name;
        sess.strict_offline = cfg.strict_offline;
        sess.csp = cfg.csp;
        sess.allow_open_link = cfg.allow_open_link;
        if sess.handshake_deadline.is_none() && !sess.initialize_seen && !sess.timed_out {
            sess.handshake_deadline = Some(
                now_s
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .map(|n| n + (HANDSHAKE_TIMEOUT_MS as f64) / 1000.0)
                    .unwrap_or(-1.0),
            );
        }
        false
    } else {
        false
    }
}

/// Reset and remove an existing bridge session (e.g. on Refresh / Retry).
pub fn reset_session(web_key: &str) {
    if let Ok(mut g) = registry().lock() {
        g.sessions.remove(web_key);
    }
}

/// Return a cheap read-only snapshot of bridge state for `web_key` / `call_id`.
pub fn snapshot(web_key: &str, call_id: &str) -> BridgeSnapshot {
    let Ok(g) = registry().lock() else {
        return BridgeSnapshot::default();
    };
    if let Some(sess) = g.sessions.get(web_key) {
        sess.snapshot()
    } else {
        BridgeSnapshot {
            height: g.reported_heights.get(call_id).copied(),
            ..BridgeSnapshot::default()
        }
    }
}

/// Queue or send `ui/notifications/tool-input-partial` (no-op once full `tool-input` was sent).
pub fn send_tool_input_partial(web_key: &str, raw_partial_json: &str) {
    let to_send = {
        let Ok(mut g) = registry().lock() else {
            return;
        };
        let Some(sess) = g.sessions.get_mut(web_key) else {
            return;
        };
        if sess.input_delivered || sess.last_partial_raw.as_deref() == Some(raw_partial_json) {
            return;
        }
        let Some(repaired) = repair_partial_tool_args(raw_partial_json) else {
            return;
        };
        sess.last_partial_raw = Some(raw_partial_json.to_owned());
        sess.send_or_queue(json!({
            "jsonrpc": "2.0",
            "method": "ui/notifications/tool-input-partial",
            "params": { "arguments": Value::Object(repaired) },
        }))
    };
    if let Some(msg) = to_send {
        web_post(web_key, &msg);
    }
}

/// Queue or send `ui/notifications/tool-input` (delivered at most once per bridge session).
pub fn send_tool_input(web_key: &str, args: Value) {
    let args_obj = match args {
        Value::Object(map) => Value::Object(map),
        _ => Value::Object(Map::new()),
    };
    let to_send = {
        let Ok(mut g) = registry().lock() else {
            return;
        };
        let Some(sess) = g.sessions.get_mut(web_key) else {
            return;
        };
        if sess.input_delivered {
            return;
        }
        sess.input_delivered = true;
        sess.send_or_queue(json!({
            "jsonrpc": "2.0",
            "method": "ui/notifications/tool-input",
            "params": { "arguments": args_obj },
        }))
    };
    if let Some(msg) = to_send {
        web_post(web_key, &msg);
    }
}

/// Queue or send `ui/notifications/tool-result` (deduplicated against the last delivered payload).
pub fn send_tool_result(web_key: &str, result: McpAppToolResultPayload) {
    let params = result.to_json();
    let to_send = {
        let Ok(mut g) = registry().lock() else {
            return;
        };
        let Some(sess) = g.sessions.get_mut(web_key) else {
            return;
        };
        if sess.last_result_sent.as_ref() == Some(&params) {
            return;
        }
        sess.last_result_sent = Some(params.clone());
        sess.send_or_queue(json!({
            "jsonrpc": "2.0",
            "method": "ui/notifications/tool-result",
            "params": params,
        }))
    };
    if let Some(msg) = to_send {
        web_post(web_key, &msg);
    }
}

/// Queue or send `ui/notifications/tool-cancelled` (deduplicated per reason).
pub fn send_tool_cancelled(web_key: &str, reason: &str) {
    let to_send = {
        let Ok(mut g) = registry().lock() else {
            return;
        };
        let Some(sess) = g.sessions.get_mut(web_key) else {
            return;
        };
        if sess.cancelled_sent.as_deref() == Some(reason) {
            return;
        }
        sess.cancelled_sent = Some(reason.to_owned());
        sess.send_or_queue(json!({
            "jsonrpc": "2.0",
            "method": "ui/notifications/tool-cancelled",
            "params": { "reason": reason },
        }))
    };
    if let Some(msg) = to_send {
        web_post(web_key, &msg);
    }
}

/// Synchronize live theme, display mode, and container width to the view via
/// `ui/notifications/host-context-changed` (no-op before `initialized` or when unchanged).
pub fn sync_host_context(
    web_key: &str,
    dark: bool,
    display_mode: DisplayMode,
    container_width: f32,
) {
    let width = if container_width.is_finite() && container_width > 0.0 {
        container_width
    } else {
        720.0
    };
    let rounded_w = width.round() as i64;
    let to_send = {
        let Ok(mut g) = registry().lock() else {
            return;
        };
        let Some(sess) = g.sessions.get_mut(web_key) else {
            return;
        };
        sess.dark = dark;
        sess.display_mode = display_mode;
        sess.container_width = width;
        if !sess.initialized {
            return;
        }
        let tuple = (dark, display_mode, rounded_w);
        if sess.last_sent_context == Some(tuple) {
            return;
        }
        sess.last_sent_context = Some(tuple);
        Some(json!({
            "jsonrpc": "2.0",
            "method": "ui/notifications/host-context-changed",
            "params": sess.build_host_context(),
        }))
    };
    if let Some(msg) = to_send {
        web_post(web_key, &msg);
    }
}

/// Send `ui/resource-teardown` to an initialized view and arm the 500 ms cleanup grace period,
/// or remove an uninitialized session immediately (`mcp-app-bridge.ts#teardown`).
pub fn teardown(web_key: &str, now_s: Option<f64>, tx: Option<&mut Tx>) {
    let post_msg: Option<(Value, Option<f64>)> = {
        let Ok(mut g) = registry().lock() else {
            return;
        };
        let Some(sess) = g.sessions.get_mut(web_key) else {
            return;
        };
        if !sess.initialized {
            g.sessions.remove(web_key);
            return;
        }
        if sess.pending_teardown_id.is_some() {
            return;
        }
        let id = next_teardown_id();
        let deadline = now_s.map(|n| n + (TEARDOWN_GRACE_MS as f64) / 1000.0);
        sess.pending_teardown_id = Some(id.clone());
        sess.teardown_deadline = deadline.or(Some(-1.0));
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "ui/resource-teardown",
            "params": {},
        });
        Some((msg, deadline))
    };

    if let Some((msg, deadline)) = post_msg {
        web_post(web_key, &msg);
        if let (Some(due), Some(tx)) = (deadline, tx) {
            tx.wake_at(due);
        }
    }
}

/// Handle any [`WebEvent`] emitted by [`crate::web::web_view`] for an MCP App view.
pub fn handle_web_event(web_key: &str, s: &mut State, ev: WebEvent, tx: &mut Tx) {
    match ev {
        WebEvent::Message(msg) => {
            handle_message(web_key, s, &msg, tx);
        }
        WebEvent::ContentHeight(h) => {
            if h.is_finite() && h > 0.0 {
                let changed = {
                    let Ok(mut g) = registry().lock() else {
                        return;
                    };
                    if let Some(sess) = g.sessions.get_mut(web_key) {
                        let cid = sess.call_id.clone();
                        let prev = sess.height;
                        sess.height = Some(h);
                        g.reported_heights.insert(cid, h);
                        prev.map(|p| (p - h).abs() >= 0.5).unwrap_or(true)
                    } else {
                        false
                    }
                };
                if changed {
                    tx.instant();
                }
            }
        }
        WebEvent::Console { level, text } => {
            let lvl = level.to_ascii_lowercase();
            if is_error_log_level(&lvl) {
                let added = registry()
                    .lock()
                    .ok()
                    .and_then(|mut g| g.sessions.get_mut(web_key).map(|sess| sess.push_error(text)))
                    .unwrap_or(false);
                if added {
                    tx.instant();
                }
            }
        }
        WebEvent::LinkClicked(url) => {
            if is_http_url(&url) {
                let _ = tx.open_url(&url);
            }
        }
        WebEvent::TitleChanged(_) | WebEvent::UrlChanged(_) | WebEvent::Loading(_) => {}
    }
}

/// Actions produced by pure JSON-RPC message handling so unit tests can inspect side effects
/// without requiring a live WebView or engine RPC connection.
#[derive(Debug, PartialEq)]
enum BridgeAction {
    Post(Value),
    OpenLink(String),
    SetDisplayMode {
        call_id: String,
        mode: DisplayMode,
    },
    CallTool {
        id: Value,
        session_id: String,
        call_id: String,
        name: String,
        arguments: Value,
    },
    ReadResource {
        id: Value,
        session_id: String,
        call_id: String,
        uri: String,
    },
    UiChanged,
}

/// Pure state transition for one inbound JSON-RPC 2.0 message on `sess`.
fn process_jsonrpc_message(
    sess: &mut BridgeSession,
    msg: &Value,
    reported_heights: &mut HashMap<String, f32>,
) -> (Vec<BridgeAction>, bool /* remove_session */) {
    let mut actions = Vec::new();
    let Some(obj) = msg.as_object() else {
        return (actions, false);
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return (actions, false);
    }

    let id_opt = obj.get("id");
    let method_opt = obj.get("method");

    // Reply to a host-initiated request (e.g. `ui/resource-teardown`).
    if method_opt.is_none() && is_rpc_id(id_opt) {
        if let Some(pending_id) = sess.pending_teardown_id.as_deref()
            && id_opt.and_then(Value::as_str) == Some(pending_id)
        {
            sess.pending_teardown_id = None;
            sess.teardown_deadline = None;
            return (actions, true);
        }
        return (actions, false);
    }

    let Some(method) = method_opt.and_then(Value::as_str) else {
        return (actions, false);
    };

    match method {
        "ui/notifications/sandbox-proxy-ready" => {
            actions.push(BridgeAction::Post(sess.build_sandbox_resource_ready()));
        }

        "ui/initialize" => {
            let Some(id) = id_opt.filter(|v| is_rpc_id(Some(v))).cloned() else {
                return (actions, false);
            };
            sess.initialize_seen = true;
            sess.handshake_deadline = None;
            sess.timed_out = false;
            sess.unavailable_reason = None;
            let result = sess.build_initialize_result();
            sess.last_sent_context = Some((
                sess.dark,
                sess.display_mode,
                sess.container_width.round().max(1.0) as i64,
            ));
            actions.push(BridgeAction::Post(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result,
            })));
        }

        "ui/notifications/initialized" => {
            if sess.initialized {
                return (actions, false);
            }
            sess.initialize_seen = true;
            sess.initialized = true;
            sess.handshake_deadline = None;
            sess.timed_out = false;
            sess.unavailable_reason = None;
            while let Some(queued) = sess.queued.pop_front() {
                actions.push(BridgeAction::Post(queued));
            }
            actions.push(BridgeAction::UiChanged);
        }

        "ui/notifications/size-changed" => {
            if let Some(h) = read_size_changed(msg) {
                let changed = sess.height.map(|p| (p - h).abs() >= 0.5).unwrap_or(true);
                sess.height = Some(h);
                reported_heights.insert(sess.call_id.clone(), h);
                if changed {
                    actions.push(BridgeAction::UiChanged);
                }
            }
        }

        "ui/open-link" => {
            let Some(id) = id_opt.filter(|v| is_rpc_id(Some(v))).cloned() else {
                return (actions, false);
            };
            match read_open_link(msg) {
                None => {
                    actions.push(BridgeAction::Post(rpc_error(
                        id,
                        -32602,
                        "Invalid link URL (must be http:// or https://)",
                    )));
                }
                Some((link_id, url)) => {
                    if sess.allow_open_link {
                        actions.push(BridgeAction::OpenLink(url));
                    }
                    actions.push(BridgeAction::Post(empty_result(link_id)));
                }
            }
        }

        "ui/request-display-mode" => {
            let Some(id) = id_opt.filter(|v| is_rpc_id(Some(v))).cloned() else {
                return (actions, false);
            };
            let requested = obj
                .get("params")
                .and_then(|p| p.get("mode"))
                .and_then(Value::as_str)
                .and_then(DisplayMode::parse);
            if let Some(mode) = requested {
                sess.display_mode = mode;
                actions.push(BridgeAction::SetDisplayMode {
                    call_id: sess.call_id.clone(),
                    mode,
                });
                actions.push(BridgeAction::Post(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "mode": mode.as_str() },
                })));
                actions.push(BridgeAction::UiChanged);
            } else {
                // `pip` and unknown modes return the current supported mode without changing it.
                actions.push(BridgeAction::Post(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "mode": sess.display_mode.as_str() },
                })));
            }
        }

        "tools/call" => {
            let Some(id) = id_opt.filter(|v| is_rpc_id(Some(v))).cloned() else {
                return (actions, false);
            };
            let params = obj.get("params");
            let name = params
                .and_then(|p| p.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(tool_name) = name else {
                actions.push(BridgeAction::Post(rpc_error(
                    id,
                    -32602,
                    "tools/call requires a string tool name",
                )));
                return (actions, false);
            };
            let arguments = match params.and_then(|p| p.get("arguments")) {
                Some(Value::Object(map)) => Value::Object(map.clone()),
                _ => Value::Object(Map::new()),
            };
            actions.push(BridgeAction::CallTool {
                id,
                session_id: sess.session_id.clone(),
                call_id: sess.call_id.clone(),
                name: tool_name.to_owned(),
                arguments,
            });
        }

        "resources/read" => {
            let Some(id) = id_opt.filter(|v| is_rpc_id(Some(v))).cloned() else {
                return (actions, false);
            };
            let uri = obj
                .get("params")
                .and_then(|p| p.get("uri"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(uri_str) = uri else {
                actions.push(BridgeAction::Post(rpc_error(
                    id,
                    -32602,
                    "resources/read requires a string uri",
                )));
                return (actions, false);
            };
            actions.push(BridgeAction::ReadResource {
                id,
                session_id: sess.session_id.clone(),
                call_id: sess.call_id.clone(),
                uri: uri_str.to_owned(),
            });
        }

        "notifications/message" => {
            let params = obj.get("params");
            let level = params
                .and_then(|p| p.get("level"))
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "info".to_owned());
            let text = params
                .and_then(|p| p.get("data"))
                .map(format_log_data)
                .unwrap_or_default();
            if is_error_log_level(&level) && sess.push_error(text) {
                actions.push(BridgeAction::UiChanged);
            }
        }

        "ping" => {
            if let Some(id) = id_opt.filter(|v| is_rpc_id(Some(v))).cloned() {
                actions.push(BridgeAction::Post(empty_result(id)));
            }
        }

        other => {
            // Reject unsupported methods (including deferred `ui/message` and
            // `ui/update-model-context`, per design 246 §9 Q3).
            if let Some(id) = id_opt.filter(|v| is_rpc_id(Some(v))).cloned() {
                actions.push(BridgeAction::Post(rpc_error(
                    id,
                    -32601,
                    format!("Method not found: {other}"),
                )));
            }
        }
    }

    (actions, false)
}

/// Process one inbound JSON-RPC 2.0 message from the embedded MCP App view.
pub fn handle_message(web_key: &str, s: &mut State, msg: &Value, tx: &mut Tx) {
    let actions = {
        let Ok(mut g) = registry().lock() else {
            return;
        };
        let BridgeRegistry {
            sessions,
            reported_heights,
        } = &mut *g;
        let Some(sess) = sessions.get_mut(web_key) else {
            return;
        };
        let (actions, remove) = process_jsonrpc_message(sess, msg, reported_heights);
        if remove {
            sessions.remove(web_key);
        }
        actions
    };

    let mut ui_changed = false;
    for action in actions {
        match action {
            BridgeAction::Post(reply) => {
                web_post(web_key, &reply);
            }
            BridgeAction::OpenLink(url) => {
                let _ = tx.open_url(&url);
            }
            BridgeAction::SetDisplayMode { call_id, mode } => {
                let fullscreen_key = format!("mcp-app/fullscreen/{call_id}");
                s.ui.set_open(fullscreen_key, mode == DisplayMode::Fullscreen);
                ui_changed = true;
            }
            BridgeAction::CallTool {
                id,
                session_id,
                call_id,
                name,
                arguments,
            } => {
                let wk = web_key.to_owned();
                s.rpc.call::<methods::McpAppCallTool>(
                    (session_id, call_id, name, arguments),
                    move |_s, res, _tx| {
                        let reply = match res {
                            Ok(out) => {
                                let payload = McpAppToolResultPayload::from_wire_result(&out);
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": payload.to_json(),
                                })
                            }
                            Err(err) => {
                                let msg = if err.message.trim().is_empty() {
                                    "tools/call failed".to_owned()
                                } else {
                                    err.message
                                };
                                rpc_error(id, -32000, msg)
                            }
                        };
                        web_post(&wk, &reply);
                    },
                );
            }
            BridgeAction::ReadResource {
                id,
                session_id,
                call_id,
                uri,
            } => {
                let wk = web_key.to_owned();
                s.rpc.call::<methods::McpAppReadResource>(
                    (session_id, call_id, uri),
                    move |_s, res, _tx| {
                        let reply = match res {
                            Ok(out) => {
                                let payload = McpAppResourceResultPayload {
                                    contents: out.contents,
                                };
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": payload.to_json(),
                                })
                            }
                            Err(err) => {
                                let msg = if err.message.trim().is_empty() {
                                    "resources/read failed".to_owned()
                                } else {
                                    err.message
                                };
                                rpc_error(id, -32000, msg)
                            }
                        };
                        web_post(&wk, &reply);
                    },
                );
            }
            BridgeAction::UiChanged => {
                ui_changed = true;
            }
        }
    }

    if ui_changed {
        tx.instant();
    }
}

/// Advance handshake timeout (10 s) and teardown grace period (500 ms) timers.
///
/// Zero work when no bridge sessions have active timers. Returns `true` only when visible UI state
/// changed (e.g. a view timed out waiting for `ui/initialize`).
pub fn poll(_s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let Ok(mut g) = registry().lock() else {
        return false;
    };
    if g.sessions.is_empty() {
        return false;
    }

    let mut changed = false;
    let mut soonest = f64::INFINITY;
    let mut to_remove: Vec<String> = Vec::new();

    for (key, sess) in g.sessions.iter_mut() {
        if let Some(deadline) = sess.handshake_deadline {
            if sess.initialize_seen || sess.timed_out {
                sess.handshake_deadline = None;
            } else if deadline < 0.0 {
                let due = now + (HANDSHAKE_TIMEOUT_MS as f64) / 1000.0;
                sess.handshake_deadline = Some(due);
                soonest = soonest.min(due);
            } else if now >= deadline {
                sess.handshake_deadline = None;
                sess.timed_out = true;
                sess.unavailable_reason =
                    Some("view did not initialize within 10s".to_owned());
                changed = true;
            } else {
                soonest = soonest.min(deadline);
            }
        }

        if let Some(deadline) = sess.teardown_deadline {
            if deadline < 0.0 {
                let due = now + (TEARDOWN_GRACE_MS as f64) / 1000.0;
                sess.teardown_deadline = Some(due);
                soonest = soonest.min(due);
            } else if now >= deadline {
                to_remove.push(key.clone());
            } else {
                soonest = soonest.min(deadline);
            }
        }
    }

    for key in to_remove {
        g.sessions.remove(&key);
    }

    if soonest.is_finite() {
        tx.wake_at(soonest);
    }

    changed
}

// ---------------------------------------------------------------------------
// Unit tests (mirroring `crates/desktop/ui/src/lib/mcp-app-bridge.test.ts`)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_session() -> BridgeSession {
        let cfg = BridgeConfig {
            web_key: "mcp-app/web/call-1".into(),
            session_id: "s1".into(),
            call_id: "call-1".into(),
            tool_name: "render_chart".into(),
            csp: types::McpAppCsp {
                connect_domains: Some(vec!["https://api.example.com".into()]),
                resource_domains: Some(vec!["https://*.cdn.example.com".into()]),
                frame_domains: None,
                base_uri_domains: None,
            },
            strict_offline: false,
            html: "<html><body>Hi</body></html>".into(),
            html_sha256: "abc".into(),
            dark: true,
            display_mode: DisplayMode::Inline,
            container_width: 720.0,
            allow_open_link: true,
        };
        BridgeSession::new(cfg, None, Some(0.0))
    }

    #[test]
    fn handshake_capabilities_context_and_queue_flush() {
        let mut sess = test_session();
        let mut heights = HashMap::new();

        // Queue notifications before initialization -> nothing sent yet.
        assert!(sess
            .send_or_queue(json!({"jsonrpc":"2.0","method":"ui/notifications/tool-input-partial","params":{"arguments":{"q":"par"}}}))
            .is_none());
        sess.input_delivered = true;
        assert!(sess
            .send_or_queue(json!({"jsonrpc":"2.0","method":"ui/notifications/tool-input","params":{"arguments":{"q":"full"}}}))
            .is_none());
        assert!(sess
            .send_or_queue(json!({"jsonrpc":"2.0","method":"ui/notifications/tool-result","params":{"content":[{"type":"text","text":"done"}],"structuredContent":{"ok":true},"isError":false}}))
            .is_none());

        // View sends ui/initialize.
        let (actions, remove) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":1,"method":"ui/initialize","params":{}}),
            &mut heights,
        );
        assert!(!remove);
        assert!(sess.initialize_seen);
        assert!(!sess.initialized);
        assert_eq!(actions.len(), 1);
        let BridgeAction::Post(init_reply) = &actions[0] else {
            panic!("expected Post");
        };
        assert_eq!(init_reply["result"]["protocolVersion"], MCP_APPS_PROTOCOL_VERSION);
        assert_eq!(init_reply["result"]["hostInfo"]["name"], "theuth");
        assert_eq!(init_reply["result"]["hostCapabilities"]["openLinks"], json!({}));
        assert_eq!(
            init_reply["result"]["hostCapabilities"]["serverTools"],
            json!({"listChanged": false})
        );
        assert_eq!(
            init_reply["result"]["hostCapabilities"]["serverResources"],
            json!({"listChanged": false})
        );
        assert!(init_reply["result"]["hostCapabilities"].get("message").is_none());
        assert!(
            init_reply["result"]["hostCapabilities"]
                .get("updateModelContext")
                .is_none()
        );
        assert_eq!(init_reply["result"]["hostContext"]["theme"], "dark");
        assert_eq!(
            init_reply["result"]["hostContext"]["availableDisplayModes"],
            json!(["inline", "fullscreen"])
        );
        assert!(
            init_reply["result"]["hostContext"]["styles"]["variables"]["--color-background-primary"]
                .as_str()
                .unwrap()
                .contains("light-dark(")
        );

        // View sends ui/notifications/initialized -> flushes all queued messages in order.
        let (actions2, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","method":"ui/notifications/initialized","params":{}}),
            &mut heights,
        );
        assert!(sess.initialized);
        let methods: Vec<&str> = actions2
            .iter()
            .filter_map(|a| match a {
                BridgeAction::Post(v) => v.get("method").and_then(Value::as_str),
                _ => None,
            })
            .collect();
        assert_eq!(
            methods,
            vec![
                "ui/notifications/tool-input-partial",
                "ui/notifications/tool-input",
                "ui/notifications/tool-result",
            ]
        );
    }

    #[test]
    fn rejects_deferred_and_unknown_methods() {
        let mut sess = test_session();
        let mut heights = HashMap::new();

        let (a1, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":"m1","method":"ui/message","params":{"content":"hi"}}),
            &mut heights,
        );
        assert_eq!(
            a1,
            vec![BridgeAction::Post(json!({
                "jsonrpc": "2.0",
                "id": "m1",
                "error": { "code": -32601, "message": "Method not found: ui/message" }
            }))]
        );

        let (a2, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":"m2","method":"ui/update-model-context","params":{}}),
            &mut heights,
        );
        assert_eq!(
            a2,
            vec![BridgeAction::Post(json!({
                "jsonrpc": "2.0",
                "id": "m2",
                "error": { "code": -32601, "message": "Method not found: ui/update-model-context" }
            }))]
        );
    }

    #[test]
    fn size_ping_display_mode_open_link_and_error_cap() {
        let mut sess = test_session();
        let mut heights = HashMap::new();

        // size-changed
        process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","method":"ui/notifications/size-changed","params":{"height":480}}),
            &mut heights,
        );
        assert_eq!(sess.height, Some(480.0));
        assert_eq!(heights.get("call-1"), Some(&480.0));

        // ping
        let (p, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":"p1","method":"ping"}),
            &mut heights,
        );
        assert_eq!(
            p,
            vec![BridgeAction::Post(json!({"jsonrpc":"2.0","id":"p1","result":{}}))]
        );

        // display mode fullscreen, then pip keeps fullscreen
        let (d1, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":"d1","method":"ui/request-display-mode","params":{"mode":"fullscreen"}}),
            &mut heights,
        );
        assert_eq!(sess.display_mode, DisplayMode::Fullscreen);
        assert!(d1.contains(&BridgeAction::Post(
            json!({"jsonrpc":"2.0","id":"d1","result":{"mode":"fullscreen"}})
        )));

        let (d2, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":"d2","method":"ui/request-display-mode","params":{"mode":"pip"}}),
            &mut heights,
        );
        assert_eq!(sess.display_mode, DisplayMode::Fullscreen);
        assert_eq!(
            d2,
            vec![BridgeAction::Post(
                json!({"jsonrpc":"2.0","id":"d2","result":{"mode":"fullscreen"}})
            )]
        );

        // open-link rejects javascript:
        let (l1, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":"l1","method":"ui/open-link","params":{"url":"javascript:alert(1)"}}),
            &mut heights,
        );
        assert_eq!(
            l1,
            vec![BridgeAction::Post(json!({
                "jsonrpc": "2.0",
                "id": "l1",
                "error": { "code": -32602, "message": "Invalid link URL (must be http:// or https://)" }
            }))]
        );

        // open-link accepts https://
        let (l2, _) = process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","id":"l2","method":"ui/open-link","params":{"url":"https://example.com"}}),
            &mut heights,
        );
        assert_eq!(
            l2,
            vec![
                BridgeAction::OpenLink("https://example.com".into()),
                BridgeAction::Post(json!({"jsonrpc":"2.0","id":"l2","result":{}})),
            ]
        );

        // Error cap: 20 lines x 500 chars; info ignored
        process_jsonrpc_message(
            &mut sess,
            &json!({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"info","data":"ignored"}}),
            &mut heights,
        );
        assert!(sess.errors.is_empty());
        let long = "x".repeat(600);
        for i in 0..25 {
            process_jsonrpc_message(
                &mut sess,
                &json!({"jsonrpc":"2.0","method":"notifications/message","params":{"level":"error","data":format!("{i}-{long}")}}),
                &mut heights,
            );
        }
        assert_eq!(sess.errors.len(), CONSOLE_MAX);
        assert_eq!(sess.errors[0].chars().count(), CONSOLE_CHARS);
    }

    #[test]
    fn csp_validation_and_meta_injection() {
        assert_eq!(
            validate_csp_domain("https://api.example.com").as_deref(),
            Some("https://api.example.com")
        );
        assert_eq!(
            validate_csp_domain("wss://stream.example.com:8443").as_deref(),
            Some("wss://stream.example.com:8443")
        );
        assert_eq!(
            validate_csp_domain("https://*.cdn.example.com").as_deref(),
            Some("https://*.cdn.example.com")
        );
        for bad in [
            "http://insecure.example.com",
            "*",
            "https://*.com",
            "https://example.com/path",
            "https://example.com; script-src 'unsafe-eval'",
            "javascript:alert(1)",
        ] {
            assert_eq!(validate_csp_domain(bad), None, "should reject {bad}");
        }

        let csp = types::McpAppCsp {
            connect_domains: Some(vec![
                "https://api.example.com".into(),
                "https://bad.com; script-src 'unsafe-eval'".into(),
            ]),
            resource_domains: Some(vec![
                "https://*.cdn.example.com".into(),
                "http://no.example.com".into(),
            ]),
            frame_domains: None,
            base_uri_domains: None,
        };
        let policy = build_meta_csp(Some(&csp));
        assert!(policy.contains("connect-src https://api.example.com"));
        assert!(policy.contains("script-src 'self' 'unsafe-inline' https://*.cdn.example.com"));
        assert!(!policy.contains("unsafe-eval"));
        assert!(!policy.contains("http://no.example.com"));

        let injected = inject_meta_csp(
            "<html><head><title>App</title></head><body>Hi</body></html>",
            None,
        );
        assert!(injected.contains(r#"<meta http-equiv="Content-Security-Policy""#));
        assert!(injected.contains("connect-src 'none'"));
    }

    #[test]
    fn repair_partial_args_handles_truncated_json() {
        let repaired = repair_partial_tool_args(r#"{"title": "Sales", "rows": [1, 2"#).unwrap();
        assert_eq!(repaired.get("title"), Some(&json!("Sales")));
        assert_eq!(repaired.get("rows"), Some(&json!([1, 2])));
        assert!(repair_partial_tool_args("").is_none());
    }
}
