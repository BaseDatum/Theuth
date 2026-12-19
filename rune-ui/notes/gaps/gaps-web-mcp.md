# Lane: `gaps-web-mcp`

Owner of:
- `rune-ui/src/web/mcp_bridge.rs` (new)
- `rune-ui/src/session/mcp_app_card.rs` (updated)
- `rune-ui/notes/gaps/gaps-web-mcp.md` (this file)

Consumes **SEAM W** (`crate::web`, owned by `gaps-web-host`). Zero new Cargo dependencies and zero new wire methods required.

---

## Required Integrator Edits (Outside Owned Files)

### 1. `rune-ui/src/session/mod.rs` — Wire `mcp_app_card::poll`

In `pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool` (lines 603–612), add `let h = mcp_app_card::poll(s, now, tx);` and include `|| h` in the return value. This drives:
- Draining queued `McpAppGetView` fetches once `s.conn == ConnState::Open` (e.g. cards mounted while reconnecting or whose `mcp_app` metadata arrived post-mount).
- Advancing `crate::web::mcp_bridge::poll` timers (10 s `ui/initialize` handshake timeout and 500 ms `ui/resource-teardown` grace period).

Exact edit in `rune-ui/src/session/mod.rs`:
```rust
pub fn poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    let a = scroll::poll(s, now, tx);
    let b = approvals_store::poll(s, now, tx);
    let c = cells::poll(s, now, tx);
    let d = media_player::poll(s, now, tx);
    let e = poll_copy_resets(s, now, tx);
    let f = job_card::poll(s, now, tx);
    let g = citations::poll(s, now, tx);
    let h = mcp_app_card::poll(s, now, tx);
    a || b || c || d || e || f || g || h
}
```

### 2. Verify `rune-ui/src/web/mod.rs` declares `pub mod mcp_bridge;`

Already added by `gaps-web-host` at `rune-ui/src/web/mod.rs:27` (`pub mod mcp_bridge;`). Confirm it remains present after merging `gaps-web-host`'s edits (along with `mod web;` in `rune-ui/src/main.rs` and `crate::web::setup`/`poll` in `rune-ui/src/app.rs`).

### 3. Optional minor parity note in `rune-ui/src/session/message_tool.rs` (line 82)

`reduce.rs` serializes `types::McpAppRef` into `meta["mcp_app"]` with snake_case `unavailable_reason`. Currently `message_tool.rs:82` checks `json_str(mcp_app, &["unavailable", "unavailableReason"])` (missing `"unavailable_reason"`), so `unavailable_reason` falls through to `mcp_app_card::view`, which renders the dedicated `"Interactive view unavailable"` fallback card (matching React `McpAppCard` fallback) AND native `McpJsonRenderApp` fallback if a `render_ui` payload is present. Keeping line 82 as-is gives richer fallback rendering; no change is strictly required unless plain-tool fallback is preferred.

---

## Seam Alignment & Deviations

- **SEAM W (`crate::web`)**: Consumed verbatim with **zero deviations**:
  - `WebSpec`, `WebSource::Html`, `WebHeight::{Fixed, Fill}`, `WebSandbox::McpApp`, `WebEvent::{Message, ContentHeight, Console, LinkClicked, TitleChanged, UrlChanged, Loading}`, `web_view`, `web_post`.
- **No new wire methods or wire types**: Uses existing `methods::McpAppGetView`, `methods::McpAppCallTool`, `methods::McpAppReadResource`, `methods::AppCallTool`, `methods::AppCallStatus`, `methods::AppClose`, and `types::{McpAppView, McpAppCsp, McpAppToolCallResult, McpAppReadResourceResult, AppToolResult, CallArgs, CallStatus, Trigger}`.
- **No new Cargo dependencies**: Uses only `rune`, `serde_json`, `std`, and existing workspace modules.

---

## Design Decisions

1. **Full SEP-1865 (`io.modelcontextprotocol/ui`, `2026-01-26`) JSON-RPC 2.0 host bridge (`src/web/mcp_bridge.rs`):**
   - Ported faithfully from `crates/desktop/ui/src/lib/mcp-app-bridge.ts` + `mcp-app-bridge.test.ts`:
     - `ui/initialize` handshake replying with `protocolVersion: "2026-01-26"`, `hostInfo: { name: "theuth", version: "0.1.0" }`, `hostCapabilities: { openLinks: {}, serverTools: {}, serverResources: {}, logging: {} }`, and `hostContext` (`theme`, `displayMode`, `availableDisplayModes: ["inline", "fullscreen"]`, `containerDimensions: { width, maxHeight: 2000 }`, `platform: "desktop"`, `locale`, `timeZone`, `styles.variables` with all 49 SEP-1865 `light-dark(...)` tokens derived from `theme::light()` / `theme::dark()`, plus `toolInfo`).
     - `ui/notifications/initialized` flushes queued host -> app notifications (`tool-input-partial`, `tool-input`, `tool-result`, `tool-cancelled`) and enables live `host-context-changed` pushes.
     - `ui/notifications/sandbox-proxy-ready` -> replies with `ui/notifications/sandbox-resource-ready` (html + csp + permissions).
     - `tools/call` -> off-UI-thread `s.rpc.call::<methods::McpAppCallTool>` replying via `crate::web::web_post` (returns `-32602` for missing tool name, `-32000` on engine error).
     - `resources/read` -> off-UI-thread `s.rpc.call::<methods::McpAppReadResource>` replying via `crate::web::web_post` (returns `-32602` for missing URI, `-32000` on engine error).
     - `ui/notifications/size-changed` + `WebEvent::ContentHeight` -> updates height clamped to `[80.0, 2000.0]`, remembered per `call_id` across scroll/remounts (`reported_heights`).
     - `ui/open-link` + `WebEvent::LinkClicked` -> validates `http://` / `https://` scheme (rejecting `javascript:`, `file:`, `data:`, etc. with `-32602`), opens externally via `tx.open_url`, replies `{}` (or `{ isError: true }` when blocked).
     - `ui/request-display-mode` -> toggles `mcp-app/fullscreen/{call_id}` for `inline`/`fullscreen`; `pip` and unknown modes return the current supported mode without changing it.
     - `notifications/message` + `WebEvent::Console` -> captures error-level messages (`error`, `critical`, `alert`, `emergency`), capped at 20 lines × 500 chars, exposed in the card's error badge & drawer.
     - `ping` -> `{}` reply.
     - **Security parity on `ui/message` & `ui/update-model-context` (design 246 §9 Q3):** Deliberately omitted from `hostCapabilities` and rejected with JSON-RPC `-32601` (`Method not found: <method>`), matching `mcp-app-bridge.ts:11-12, 450` and `mcp-app-bridge.test.ts:118-119, 146-151`.
     - **Timers:** 10 s `ui/initialize` handshake timeout (marks view unavailable with `"view did not initialize within 10s"`) and `ui/resource-teardown` with 500 ms grace period on unmount/close.
     - **Streaming partial tool args:** Full balanced JSON repair port (`repair_partial_tool_args`) handling unclosed strings, trailing escapes, incomplete literals, trailing commas, dangling keys/colons, and unclosed arrays/objects.

2. **CSP `<meta>` pre-injection (cached once on fetch):**
   - `WebSpec` (frozen SEAM W) does not carry a CSP field. When `McpAppGetView` resolves, `mcp_app_card.rs` validates all CSP domains (`validate_csp_domain` matching `mcp-app-bridge.ts#validateCspDomain` — rejects wildcards, IP literals, non-HTTPS except localhost/127.0.0.1, userinfo, query/fragment, etc.), builds the strict `<meta http-equiv="Content-Security-Policy">` tag (`build_meta_csp`), injects it once via `inject_meta_csp`, and caches `prepared_html: Arc<str>` in `ViewCache`. When `strict_offline` is true, an offline-only CSP (`default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; ...`) is injected.

3. **Single live `web_view` across inline <-> fullscreen transitions:**
   - Previously `mcp_app_card.rs` rendered `render_frame_card` twice when fullscreen was active (inline + modal portal). With a native `web_view`, mounting two elements with the same `WebSpec.key` would collide.
   - Now the outer `mcp-app/card/{call_id}` element holds `on_mount`/`on_unmount` and stays mounted across fullscreen toggles. When `is_fullscreen == true`, the inline slot renders a compact `"Viewing <server> in fullscreen"` placeholder with an `"Exit fullscreen"` button, while the single live `web_view` (`WebHeight::Fill`) mounts inside the `OVERLAY_MODALS` portal. Exiting fullscreen via `Escape`, backdrop click, or Minimize immediately syncs `DisplayMode::Inline` to the bridge.

4. **Performance & non-blocking guarantees:**
   - `ViewCache` (`OnceLock<Mutex<ViewCache>>`) stores `Arc<McpAppView>`, `prepared_html: Arc<str>`, `PageWeight`, `AppToolResult`, and `McpAppToolCallResult` directly, eliminating per-frame `serde_json::from_str` of large view blobs in `view()`.
   - Timezone lookup (`init_system_metadata`) runs off the UI thread on a background thread (`std::thread::spawn`) and caches in `OnceLock` — never blocks `view()`, `poll()`, or `on_event()`.
   - `send_tool_input`, `send_tool_result`, `send_tool_cancelled`, `send_tool_input_partial`, and `sync_host_context` all deduplicate internally so repeated `view()` passes emit zero redundant `web_post` calls.
   - `poll()` is O(1) and returns `false` when idle (no queued fetches, no active handshake/teardown deadlines).

5. **Native `McpJsonRenderApp` fallback + headless parity:**
   - Ported `crates/desktop/ui/src/mcp-app/{payload.ts, McpJsonRenderApp.tsx, registry-mcp.tsx}` (`strip_null_fields`, `extract_result_text`, `MCP_EXCLUDED_COMPONENTS = ["Model3D", "Scene3D", "ActionButton", "StreamControls", "ResultBanner"]`, `extract_json_render_payload`) rendering via `crate::session::surface::view_json_render_fence_with_ctx`.
   - Headless mode (`rune::is_headless()`) and stub entries without `resource_uri`/`html_sha256` (e.g. `tf-mcp` scene fixture) never mount OS web views or trigger failing RPCs.
   - Heavy-page gate (`meta.heavy_gate`) matches `page-weight.ts:4`: desktop does not auto-gate by byte size (since `ui://theuth/json-render.html` exceeds 512 KB), gating only when explicitly requested by `meta.heavy_gate`.
