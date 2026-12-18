//! Design 246: MCP Apps (`io.modelcontextprotocol/ui`, SEP-1865) host-side
//! discovery, metadata parsing, `ui://` resource validation, LRU caching, and
//! per-call raw result capture.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use parking_lot::Mutex;
use rmcp::model::{CallToolResult, ReadResourceRequestParams, ResourceContents};
use runtime::SessionId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::Service;

/// SEP-1724 extension identifier for MCP Apps (SEP-1865).
pub const MCP_APPS_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";
/// Required MIME type for MCP App HTML resources.
pub const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
/// Maximum decoded size of an MCP App HTML resource (10 MiB).
pub const MAX_MCP_APP_HTML_BYTES: usize = 10 * 1024 * 1024;
/// Maximum size of a resource returned via view `resources/read` (5 MiB).
pub const MAX_MCP_APP_RESOURCE_BYTES: usize = 5 * 1024 * 1024;
/// In-memory `ui://` resource cache entry ceiling.
const APP_CACHE_MAX_ENTRIES: usize = 32;
/// In-memory `ui://` resource cache total decoded HTML byte ceiling (64 MiB).
const APP_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Timeout for a single `resources/read("ui://...")` fetch.
const RESOURCE_READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum in-flight / unconsumed raw MCP tool-call captures retained in memory.
const MAX_CAPTURES: usize = 128;

/// Validated `_meta.ui.csp` allowlists declared by an MCP App resource.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase", default)]
pub struct McpAppCsp {
    /// Allowed `connect-src` origins (`https://` or `wss://`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connect_domains: Vec<String>,
    /// Allowed `script-src`/`style-src`/`img-src`/`font-src`/`media-src` origins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_domains: Vec<String>,
    /// Allowed `frame-src` origins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frame_domains: Vec<String>,
    /// Allowed `base-uri` origins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_uri_domains: Vec<String>,
}

impl McpAppCsp {
    /// Total number of declared allowlist entries across all directives.
    pub fn domain_count(&self) -> usize {
        self.connect_domains.len()
            + self.resource_domains.len()
            + self.frame_domains.len()
            + self.base_uri_domains.len()
    }

    /// True when no external domains are declared in any directive.
    pub fn is_empty(&self) -> bool {
        self.domain_count() == 0
    }
}

/// Parsed `_meta.ui` metadata on an MCP tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpAppToolMeta {
    /// Validated `ui://` resource URI if declared on the tool.
    pub resource_uri: Option<String>,
    /// Whether the tool is exposed to the LLM (`ListTools`). Defaults to `true`.
    pub model_visible: bool,
    /// Whether the tool may be invoked by an embedded MCP App view (`tools/call`). Defaults to `true`.
    pub app_callable: bool,
}

impl Default for McpAppToolMeta {
    fn default() -> Self {
        Self {
            resource_uri: None,
            model_visible: true,
            app_callable: true,
        }
    }
}

/// Fetched, validated MCP App HTML view resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpAppResource {
    /// The `ui://` resource URI.
    pub uri: String,
    /// Decoded UTF-8 HTML5 payload (≤ 10 MiB).
    pub html: String,
    /// Lowercase hex SHA-256 digest of `html`.
    pub html_sha256: String,
    /// Validated `_meta.ui.csp` allowlist declared by the resource.
    pub csp: McpAppCsp,
    /// Optional `_meta.ui.prefersBorder` hint.
    pub prefers_border: Option<bool>,
}

/// Raw MCP tool-call result + optional resolved MCP App HTML view captured
/// during `McpTool::call` for the agent loop (`ToolCallFinished` persistence)
/// and for app-initiated `mcp_app_call_tool` RPCs.
#[derive(Clone, Debug)]
pub struct McpAppCallCapture {
    /// Connected MCP server name.
    pub server: String,
    /// Remote MCP tool name.
    pub remote_tool: String,
    /// Serialized `CallToolResult.content` array.
    pub content: Value,
    /// Optional `CallToolResult.structuredContent`.
    pub structured_content: Option<Value>,
    /// Optional `CallToolResult._meta`.
    pub meta: Option<Value>,
    /// `CallToolResult.isError` flag.
    pub is_error: bool,
    /// Validated `ui://` HTML view resource, if fetched successfully.
    pub resource: Option<McpAppResource>,
    /// Human-readable error if fetching/validating the `ui://` resource failed.
    pub resource_error: Option<String>,
}

/// Parse `_meta.ui.resourceUri` (with deprecated `_meta["ui/resourceUri"]` fallback)
/// and `_meta.ui.visibility` from an MCP tool definition.
pub fn parse_tool_meta(tool: &rmcp::model::Tool) -> McpAppToolMeta {
    let mut out = McpAppToolMeta::default();
    let Some(meta) = tool.meta.as_ref() else {
        return out;
    };
    let ui = meta.get("ui").and_then(Value::as_object);

    // `_meta.ui.resourceUri`, falling back to deprecated flat `_meta["ui/resourceUri"]`.
    let raw_uri = ui
        .and_then(|u| u.get("resourceUri"))
        .and_then(Value::as_str)
        .or_else(|| meta.get("ui/resourceUri").and_then(Value::as_str));
    if let Some(uri) = raw_uri {
        let trimmed = uri.trim();
        if trimmed.starts_with("ui://") && trimmed.len() > "ui://".len() {
            out.resource_uri = Some(trimmed.to_owned());
        } else {
            tracing::warn!(
                tool = %tool.name,
                uri = %uri,
                "mcp app: ignoring invalid resourceUri (must start with ui://)"
            );
        }
    }

    // `_meta.ui.visibility`: defaults to ["model", "app"] when omitted.
    if let Some(vis) = ui
        .and_then(|u| u.get("visibility"))
        .and_then(Value::as_array)
    {
        let mut model = false;
        let mut app = false;
        for v in vis {
            match v.as_str() {
                Some("model") => model = true,
                Some("app") => app = true,
                _ => {}
            }
        }
        out.model_visible = model;
        out.app_callable = app;
    }

    out
}

/// Strictly validate a single `_meta.ui.csp` origin entry per design 246 §4:
/// - must be `https://` or `wss://`
/// - valid host (optionally with a single leading `*.` subdomain wildcard, never bare `*` or `*.`)
/// - optional `:port` (1..=65535)
/// - no path, query, fragment, userinfo (`@`), whitespace, or CSP delimiters (`;`, `'`, `"`, `\r`, `\n`)
pub fn validate_csp_domain(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 255 {
        return None;
    }
    let (scheme, rest) = if let Some(r) = raw.strip_prefix("https://") {
        ("https://", r)
    } else {
        ("wss://", raw.strip_prefix("wss://")?)
    };
    if rest.is_empty() {
        return None;
    }
    // Reject whitespace, control chars, CSP delimiters, paths, queries, fragments, userinfo.
    if rest.bytes().any(|b| {
        b.is_ascii_whitespace()
            || b.is_ascii_control()
            || matches!(
                b,
                b';' | b'\'' | b'"' | b',' | b'\\' | b'/' | b'?' | b'#' | b'@'
            )
    }) {
        return None;
    }

    // Split optional `:port` (IPv6 bracketed literals are not permitted in domain wildcards;
    // only hostnames/IPv4 with optional port are accepted).
    let (host_part, port_part) = match rest.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (rest, None),
    };
    if host_part.contains(':') {
        return None;
    }
    if let Some(port) = port_part {
        if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n: u16 = port.parse().ok()?;
        if n == 0 {
            return None;
        }
    }

    let (wildcard, domain) = if let Some(d) = host_part.strip_prefix("*.") {
        (true, d)
    } else {
        (false, host_part)
    };
    if domain.is_empty() || domain.contains('*') || domain.starts_with('.') || domain.ends_with('.')
    {
        return None;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    // Wildcards require at least two labels (`*.example.com`, never `*.com`).
    if wildcard && labels.len() < 2 {
        return None;
    }
    for label in &labels {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return None;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return None;
        }
    }

    let lower_host = host_part.to_ascii_lowercase();
    match port_part {
        Some(p) => Some(format!("{scheme}{lower_host}:{p}")),
        None => Some(format!("{scheme}{lower_host}")),
    }
}

/// Sanitize an [`McpAppCsp`], dropping and logging non-conforming entries and deduplicating.
pub fn sanitize_csp(raw: &McpAppCsp) -> McpAppCsp {
    fn clean_list(directive: &str, list: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for entry in list {
            match validate_csp_domain(entry) {
                Some(valid) => {
                    if !out.contains(&valid) {
                        out.push(valid);
                    }
                }
                None => {
                    tracing::warn!(
                        directive,
                        entry = %entry,
                        "mcp app: dropping invalid CSP domain"
                    );
                }
            }
        }
        out
    }

    McpAppCsp {
        connect_domains: clean_list("connect-src", &raw.connect_domains),
        resource_domains: clean_list("resource-domains", &raw.resource_domains),
        frame_domains: clean_list("frame-src", &raw.frame_domains),
        base_uri_domains: clean_list("base-uri", &raw.base_uri_domains),
    }
}

fn parse_resource_meta(meta: Option<&rmcp::model::MetaObject>) -> (McpAppCsp, Option<bool>) {
    let Some(ui) = meta.and_then(|m| m.get("ui")).and_then(Value::as_object) else {
        return (McpAppCsp::default(), None);
    };
    let csp = ui
        .get("csp")
        .and_then(|v| serde_json::from_value::<McpAppCsp>(v.clone()).ok())
        .map(|c| sanitize_csp(&c))
        .unwrap_or_default();
    let prefers_border = ui.get("prefersBorder").and_then(Value::as_bool);
    (csp, prefers_border)
}

/// Validate and decode a `resources/read` response for a `ui://` MCP App resource.
pub fn parse_resource_contents(
    expected_uri: &str,
    contents: &[ResourceContents],
) -> anyhow::Result<McpAppResource> {
    if !expected_uri.starts_with("ui://") || expected_uri.len() <= "ui://".len() {
        anyhow::bail!("MCP App resource URI must start with ui:// (got {expected_uri:?})");
    }
    let item = contents
        .iter()
        .find(|c| match c {
            ResourceContents::TextResourceContents { uri, .. }
            | ResourceContents::BlobResourceContents { uri, .. } => uri == expected_uri,
            _ => false,
        })
        .or_else(|| contents.first())
        .ok_or_else(|| {
            anyhow::anyhow!("resources/read returned empty contents for {expected_uri}")
        })?;

    let (mime_type, html, meta) = match item {
        ResourceContents::TextResourceContents {
            mime_type,
            text,
            meta,
            ..
        } => {
            if text.len() > MAX_MCP_APP_HTML_BYTES {
                anyhow::bail!(
                    "MCP App HTML exceeds {} MiB limit ({} bytes)",
                    MAX_MCP_APP_HTML_BYTES >> 20,
                    text.len()
                );
            }
            (mime_type.as_deref(), text.clone(), meta.as_ref())
        }
        ResourceContents::BlobResourceContents {
            mime_type,
            blob,
            meta,
            ..
        } => {
            // Base64 expands 3 bytes → 4 chars; reject obviously oversized payloads before decoding.
            let max_b64 = (MAX_MCP_APP_HTML_BYTES / 3 + 2) * 4;
            if blob.len() > max_b64 {
                anyhow::bail!(
                    "MCP App HTML blob exceeds {} MiB limit",
                    MAX_MCP_APP_HTML_BYTES >> 20
                );
            }
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(blob.trim())
                .map_err(|e| anyhow::anyhow!("invalid base64 in MCP App resource blob: {e}"))?;
            if decoded.len() > MAX_MCP_APP_HTML_BYTES {
                anyhow::bail!(
                    "MCP App HTML exceeds {} MiB limit ({} bytes)",
                    MAX_MCP_APP_HTML_BYTES >> 20,
                    decoded.len()
                );
            }
            let html = String::from_utf8(decoded)
                .map_err(|e| anyhow::anyhow!("MCP App resource blob is not valid UTF-8: {e}"))?;
            (mime_type.as_deref(), html, meta.as_ref())
        }
        _ => anyhow::bail!("unsupported MCP resource content variant for {expected_uri}"),
    };

    let mime_ok = mime_type
        .map(str::trim)
        .is_some_and(|m| m.eq_ignore_ascii_case(MCP_APP_MIME_TYPE));
    if !mime_ok {
        anyhow::bail!(
            "MCP App resource has invalid mimeType {:?} (expected {MCP_APP_MIME_TYPE:?})",
            mime_type
        );
    }

    let html_sha256 = hex::encode(Sha256::digest(html.as_bytes()));
    let (csp, prefers_border) = parse_resource_meta(meta);

    Ok(McpAppResource {
        uri: expected_uri.to_owned(),
        html,
        html_sha256,
        csp,
        prefers_border,
    })
}

/// Fetch and validate an MCP App `ui://` resource over a connected MCP client service.
pub(super) async fn fetch_app_resource(
    service: &Service,
    uri: &str,
) -> anyhow::Result<McpAppResource> {
    if !uri.starts_with("ui://") {
        anyhow::bail!("MCP App resource URI must start with ui:// (got {uri:?})");
    }
    let res = tokio::time::timeout(
        RESOURCE_READ_TIMEOUT,
        service.read_resource(ReadResourceRequestParams::new(uri.to_owned())),
    )
    .await
    .map_err(|_| anyhow::anyhow!("resources/read timed out for {uri}"))?
    .map_err(|e| anyhow::anyhow!("resources/read failed for {uri}: {e}"))?;
    parse_resource_contents(uri, &res.contents)
}

/// In-memory LRU cache of validated MCP App HTML views per `(server, uri)`.
/// Bounded to 32 entries and 64 MiB total HTML bytes (design 246 §3).
#[derive(Default)]
pub struct McpAppResourceCache {
    inner: Mutex<CacheInner>,
}

#[derive(Default)]
struct CacheInner {
    entries: HashMap<(String, String), Arc<McpAppResource>>,
    order: VecDeque<(String, String)>,
    bytes: usize,
}

impl CacheInner {
    fn remove_key(&mut self, key: &(String, String)) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes = self.bytes.saturating_sub(entry.html.len());
            self.order.retain(|k| k != key);
        }
    }
}

impl McpAppResourceCache {
    /// Create an empty LRU cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Look up a cached `ui://` resource for `(server, uri)` and mark it recently used.
    pub fn get(&self, server: &str, uri: &str) -> Option<Arc<McpAppResource>> {
        let key = (server.to_owned(), uri.to_owned());
        let mut inner = self.inner.lock();
        let entry = inner.entries.get(&key).cloned()?;
        if let Some(pos) = inner.order.iter().position(|k| k == &key) {
            inner.order.remove(pos);
            inner.order.push_back(key);
        }
        Some(entry)
    }

    /// Insert or replace a validated `ui://` resource for `server`, evicting LRU entries past budget.
    pub fn insert(&self, server: &str, resource: McpAppResource) -> Arc<McpAppResource> {
        let key = (server.to_owned(), resource.uri.clone());
        let arc = Arc::new(resource);
        let mut inner = self.inner.lock();
        inner.remove_key(&key);
        inner.bytes = inner.bytes.saturating_add(arc.html.len());
        inner.entries.insert(key.clone(), Arc::clone(&arc));
        inner.order.push_back(key);
        while inner.order.len() > 1
            && (inner.order.len() > APP_CACHE_MAX_ENTRIES || inner.bytes > APP_CACHE_MAX_BYTES)
        {
            if let Some(oldest) = inner.order.front().cloned() {
                inner.remove_key(&oldest);
            } else {
                break;
            }
        }
        arc
    }

    /// Evict every cached `ui://` resource belonging to `server`.
    pub fn invalidate_server(&self, server: &str) {
        let mut inner = self.inner.lock();
        let keys: Vec<(String, String)> = inner
            .entries
            .keys()
            .filter(|(s, _)| s == server)
            .cloned()
            .collect();
        for key in keys {
            inner.remove_key(&key);
        }
    }

    /// Evict one cached `(server, uri)` entry.
    pub fn invalidate_uri(&self, server: &str, uri: &str) {
        let mut inner = self.inner.lock();
        inner.remove_key(&(server.to_owned(), uri.to_owned()));
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.lock().entries.len()
    }
}

/// Process-local bounded capture store for raw MCP `CallToolResult` + resolved
/// MCP App HTML views keyed by `(SessionId, call_id)`.
#[derive(Default)]
struct CaptureInner {
    map: HashMap<(SessionId, String), McpAppCallCapture>,
    order: VecDeque<(SessionId, String)>,
}

fn captures() -> &'static Mutex<CaptureInner> {
    static STORE: OnceLock<Mutex<CaptureInner>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(CaptureInner::default()))
}

/// Record a raw MCP tool-call capture for `(session, call_id)`.
pub(super) fn put_mcp_app_capture(session: SessionId, call_id: String, capture: McpAppCallCapture) {
    let key = (session, call_id);
    let mut inner = captures().lock();
    if inner.map.contains_key(&key) {
        inner.order.retain(|k| k != &key);
    }
    inner.map.insert(key.clone(), capture);
    inner.order.push_back(key);
    while inner.order.len() > MAX_CAPTURES {
        if let Some(oldest) = inner.order.pop_front() {
            inner.map.remove(&oldest);
        }
    }
}

/// Consume the raw MCP tool-call capture for `(session, call_id)` if present.
pub fn take_mcp_app_capture(session: SessionId, call_id: &str) -> Option<McpAppCallCapture> {
    let key = (session, call_id.to_owned());
    let mut inner = captures().lock();
    inner.order.retain(|k| k != &key);
    inner.map.remove(&key)
}

/// Maximum `tools/call` requests from one `(session, call_id)` MCP App view per 10 s window.
pub const MCP_APP_MAX_CALLS_PER_WINDOW: usize = 10;
/// Sliding window duration for [`MCP_APP_MAX_CALLS_PER_WINDOW`].
pub const MCP_APP_RATE_WINDOW: Duration = Duration::from_secs(10);
/// Maximum concurrent in-flight `tools/call` invocations per `(session, call_id)` view.
pub const MCP_APP_MAX_CONCURRENT_CALLS: usize = 2;

/// Return `true` if any string value or object key in `v` contains a vault secret or
/// env-file placeholder (`{{secret:...}}` or `{{env_file:...}}`, case-insensitive).
/// Untrusted MCP App views must never trigger vault expansion (design 246 §4).
pub fn contains_secret_placeholder(v: &Value) -> bool {
    fn has_token(s: &str) -> bool {
        let lower = s.to_ascii_lowercase();
        lower.contains("{{secret:") || lower.contains("{{env_file:")
    }
    match v {
        Value::String(s) => has_token(s),
        Value::Array(arr) => arr.iter().any(contains_secret_placeholder),
        Value::Object(map) => map
            .iter()
            .any(|(k, val)| has_token(k) || contains_secret_placeholder(val)),
        _ => false,
    }
}

/// Wire payload returned by `mcp_app_read_resource` (vault-redacted, size-capped at 5 MiB).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS), ts(export))]
#[serde(rename_all = "camelCase")]
pub struct McpAppReadResourceResult {
    /// Serialized MCP `ResourceContents` entries, redacted through the vault.
    pub contents: Vec<Value>,
}

/// Per-`(session, call_id)` rate limiter for MCP App `tools/call` invocations (design 246 §4):
/// - max 10 calls / 10 s sliding window
/// - max 2 concurrent in-flight calls
/// - max 1 pending approval card at a time
#[derive(Default)]
pub struct McpAppRateLimiter {
    inner: Arc<Mutex<RateLimiterInner>>,
}

#[derive(Default)]
struct RateLimiterInner {
    /// Recent call timestamps within the sliding window per `(session, call_id)`.
    windows: HashMap<(SessionId, String), VecDeque<Instant>>,
    /// Current in-flight call counts per `(session, call_id)`.
    in_flight: HashMap<(SessionId, String), usize>,
    /// Active pending approval cards per `(session, call_id)`.
    pending_approvals: HashSet<(SessionId, String)>,
}

/// RAII permit releasing an in-flight `tools/call` slot on drop.
pub struct McpAppCallPermit {
    inner: Arc<Mutex<RateLimiterInner>>,
    key: (SessionId, String),
}

impl Drop for McpAppCallPermit {
    fn drop(&mut self) {
        let mut inner = self.inner.lock();
        if let Some(count) = inner.in_flight.get_mut(&self.key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                inner.in_flight.remove(&self.key);
            }
        }
    }
}

/// RAII permit releasing the one pending-approval slot for `(session, call_id)` on drop.
pub struct McpAppApprovalPermit {
    inner: Arc<Mutex<RateLimiterInner>>,
    key: (SessionId, String),
}

impl Drop for McpAppApprovalPermit {
    fn drop(&mut self) {
        self.inner.lock().pending_approvals.remove(&self.key);
    }
}

impl McpAppRateLimiter {
    /// Create a fresh rate limiter instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Process-wide singleton used by RPC handlers and `ToolRegistry`.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<McpAppRateLimiter> = OnceLock::new();
        GLOBAL.get_or_init(McpAppRateLimiter::default)
    }

    /// Acquire a `tools/call` slot for `(session, call_id)`, enforcing the 10 / 10 s
    /// sliding window and 2-concurrent-call limits.
    pub fn try_acquire_call(
        &self,
        session: SessionId,
        call_id: &str,
    ) -> Result<McpAppCallPermit, &'static str> {
        let now = Instant::now();
        let key = (session, call_id.to_owned());
        let mut inner = self.inner.lock();

        if inner.in_flight.get(&key).copied().unwrap_or(0) >= MCP_APP_MAX_CONCURRENT_CALLS {
            return Err("rate limited");
        }
        let window = inner.windows.entry(key.clone()).or_default();
        while window
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= MCP_APP_RATE_WINDOW)
        {
            window.pop_front();
        }
        if window.len() >= MCP_APP_MAX_CALLS_PER_WINDOW {
            return Err("rate limited");
        }
        window.push_back(now);
        *inner.in_flight.entry(key.clone()).or_default() += 1;
        Ok(McpAppCallPermit {
            inner: Arc::clone(&self.inner),
            key,
        })
    }

    /// Acquire the single pending-approval slot for `(session, view_call_id)`.
    pub fn try_acquire_approval(
        &self,
        session: SessionId,
        view_call_id: &str,
    ) -> Result<McpAppApprovalPermit, &'static str> {
        let key = (session, view_call_id.to_owned());
        let mut inner = self.inner.lock();
        if !inner.pending_approvals.insert(key.clone()) {
            return Err("rate limited");
        }
        Ok(McpAppApprovalPermit {
            inner: Arc::clone(&self.inner),
            key,
        })
    }
}

/// Build an [`McpAppCallCapture`] from a raw `CallToolResult` before materialization.
pub(super) fn capture_from_result(
    server: String,
    remote_tool: String,
    result: &CallToolResult,
    resource: Option<McpAppResource>,
    resource_error: Option<String>,
) -> McpAppCallCapture {
    let content = serde_json::to_value(&result.content).unwrap_or(Value::Array(Vec::new()));
    let meta = result
        .meta
        .as_ref()
        .and_then(|m| serde_json::to_value(m).ok());
    McpAppCallCapture {
        server,
        remote_tool,
        content,
        structured_content: result.structured_content.clone(),
        meta,
        is_error: result.is_error.unwrap_or(false),
        resource,
        resource_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{JsonObject, MetaObject, Tool};

    fn tool_with_meta(meta: Option<Value>) -> Tool {
        let mut t = Tool::new("demo", "demo tool", Arc::new(JsonObject::new()));
        if let Some(Value::Object(map)) = meta {
            t.meta = Some(MetaObject(map));
        }
        t
    }

    #[test]
    fn parse_tool_meta_defaults_and_fallback() {
        let plain = parse_tool_meta(&tool_with_meta(None));
        assert_eq!(plain.resource_uri, None);
        assert!(plain.model_visible);
        assert!(plain.app_callable);

        let standard = parse_tool_meta(&tool_with_meta(Some(serde_json::json!({
            "ui": {
                "resourceUri": "ui://demo/view.html",
                "visibility": ["app"]
            }
        }))));
        assert_eq!(
            standard.resource_uri.as_deref(),
            Some("ui://demo/view.html")
        );
        assert!(!standard.model_visible);
        assert!(standard.app_callable);

        let deprecated = parse_tool_meta(&tool_with_meta(Some(serde_json::json!({
            "ui/resourceUri": "ui://legacy/index.html"
        }))));
        assert_eq!(
            deprecated.resource_uri.as_deref(),
            Some("ui://legacy/index.html")
        );
        assert!(deprecated.model_visible);
        assert!(deprecated.app_callable);

        let model_only = parse_tool_meta(&tool_with_meta(Some(serde_json::json!({
            "ui": { "visibility": ["model"] }
        }))));
        assert!(model_only.model_visible);
        assert!(!model_only.app_callable);

        let bad_scheme = parse_tool_meta(&tool_with_meta(Some(serde_json::json!({
            "ui": { "resourceUri": "https://evil.example/app.html" }
        }))));
        assert_eq!(bad_scheme.resource_uri, None);
    }

    #[test]
    fn validate_csp_domain_accepts_and_rejects_strictly() {
        assert_eq!(
            validate_csp_domain("https://api.example.com"),
            Some("https://api.example.com".into())
        );
        assert_eq!(
            validate_csp_domain("wss://stream.example.com:8443"),
            Some("wss://stream.example.com:8443".into())
        );
        assert_eq!(
            validate_csp_domain("https://*.cdn.example.com"),
            Some("https://*.cdn.example.com".into())
        );
        assert_eq!(
            validate_csp_domain("https://API.Example.COM"),
            Some("https://api.example.com".into())
        );

        for bad in [
            "",
            "*",
            "https://*",
            "https://*.*",
            "https://*.com",
            "http://insecure.example.com",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://example.com/path",
            "https://example.com?q=1",
            "https://example.com#frag",
            "https://user@example.com",
            "https://example.com; script-src 'unsafe-eval'",
            "https://example.com 'unsafe-inline'",
            "https://example.com\nX-Evil: 1",
            "https://a.*.example.com",
            "https://example.com:0",
            "https://example.com:99999",
        ] {
            assert_eq!(validate_csp_domain(bad), None, "must reject {bad:?}");
        }
    }

    #[test]
    fn parse_resource_contents_validates_scheme_mime_size_and_blob() {
        let mut meta = serde_json::Map::new();
        meta.insert(
            "ui".into(),
            serde_json::json!({
                "csp": {
                    "connectDomains": ["https://api.example.com", "http://bad.example"],
                    "resourceDomains": ["https://*.cdn.example.com"]
                },
                "prefersBorder": true
            }),
        );
        let text_item = ResourceContents::text("<h1>hi</h1>", "ui://demo/app.html")
            .with_mime_type(MCP_APP_MIME_TYPE)
            .with_meta(MetaObject(meta));
        let res = parse_resource_contents("ui://demo/app.html", &[text_item]).unwrap();
        assert_eq!(res.html, "<h1>hi</h1>");
        assert_eq!(res.csp.connect_domains, vec!["https://api.example.com"]);
        assert_eq!(res.csp.resource_domains, vec!["https://*.cdn.example.com"]);
        assert_eq!(res.prefers_border, Some(true));

        // Base64 blob works too.
        let b64 = base64::engine::general_purpose::STANDARD.encode("<p>blob</p>");
        let blob_item =
            ResourceContents::blob(b64, "ui://demo/blob.html").with_mime_type(MCP_APP_MIME_TYPE);
        let res = parse_resource_contents("ui://demo/blob.html", &[blob_item]).unwrap();
        assert_eq!(res.html, "<p>blob</p>");

        // Wrong MIME fails.
        let wrong_mime =
            ResourceContents::text("<h1>hi</h1>", "ui://demo/app.html").with_mime_type("text/html");
        assert!(parse_resource_contents("ui://demo/app.html", &[wrong_mime]).is_err());

        // Non-ui:// scheme fails.
        let wrong_scheme = ResourceContents::text("<h1>hi</h1>", "https://example.com/a.html")
            .with_mime_type(MCP_APP_MIME_TYPE);
        assert!(parse_resource_contents("https://example.com/a.html", &[wrong_scheme]).is_err());

        // > 10 MiB fails.
        let huge = "a".repeat(MAX_MCP_APP_HTML_BYTES + 1);
        let huge_item =
            ResourceContents::text(huge, "ui://demo/huge.html").with_mime_type(MCP_APP_MIME_TYPE);
        assert!(parse_resource_contents("ui://demo/huge.html", &[huge_item]).is_err());
    }

    #[test]
    fn resource_cache_evicts_lru_and_invalidates() {
        let cache = McpAppResourceCache::new();
        for i in 0..=APP_CACHE_MAX_ENTRIES {
            cache.insert(
                "srv",
                McpAppResource {
                    uri: format!("ui://srv/{i}.html"),
                    html: format!("<p>{i}</p>"),
                    html_sha256: format!("{i:064x}"),
                    csp: McpAppCsp::default(),
                    prefers_border: None,
                },
            );
        }
        assert_eq!(cache.len(), APP_CACHE_MAX_ENTRIES);
        assert!(cache.get("srv", "ui://srv/0.html").is_none());
        assert!(cache.get("srv", "ui://srv/1.html").is_some());

        cache.invalidate_uri("srv", "ui://srv/1.html");
        assert!(cache.get("srv", "ui://srv/1.html").is_none());

        cache.invalidate_server("srv");
        assert_eq!(cache.len(), 0);
    }
}
