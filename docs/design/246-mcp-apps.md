# 246 — MCP Apps in theuth

Status: design · 2026-12-15 · task `01a25d8a-4a79` · builds on 120 (inline sandboxed pages), 158 §12 (`crates/mcp-server`), 30/123 (json-render surface), and 229 (`PageProfile`).

## 1. What and why

MCP Apps (`io.modelcontextprotocol/ui`, SEP-1865) standardize how MCP servers deliver interactive HTML user interfaces alongside tool results and talk back to hosts over JSON-RPC 2.0 `postMessage`. Supporting both halves closes two gaps in theuth at once. On the **host half**, any MCP server a user connects that advertises a `ui://` resource on its tools will render live, sandboxed, interactive UI directly inside theuth chats (desktop, web, iPad, iPhone), with page-initiated tool calls routed through theuth's existing risk policy and approval cards. On the **server half**, `crates/mcp-server` (loopback HTTP, `t mcp` stdio, and the public share edge) will expose theuth's json-render catalog as an MCP App (`render_ui` + `ui://theuth/json-render.html`), so external clients—Claude, ChatGPT, Cursor, VS Code Copilot, Goose—render theuth's cards, charts, and diagrams visually instead of dumping raw JSON.

## 2. Protocol

theuth targets **SEP-1865 Stable (`2026-01-26`)** (`LATEST_PROTOCOL_VERSION = "2026-01-26"` in `@modelcontextprotocol/ext-apps`), negotiated via SEP-1724 extension capabilities on core MCP (`rmcp 3.8.0`).

- **Extension ID & capability negotiation:** Clients send `capabilities.extensions["io.modelcontextprotocol/ui"] = { "mimeTypes": ["text/html;profile=mcp-app"] }` in MCP `initialize`.
- **Tool `_meta` keys:**
  - `_meta.ui.resourceUri`: `ui://` URI pointing to the server's HTML view resource. Host accepts deprecated flat `_meta["ui/resourceUri"]` as read fallback; server emits `_meta.ui.resourceUri` only.
  - `_meta.ui.visibility`: `Array<"model" | "app">`, defaulting to `["model", "app"]` when omitted. Tools omitting `"model"` are hidden from the LLM; tools omitting `"app"` cannot be invoked by a view.
- **UI Resource format (`resources/list`, `resources/read`):**
  - URI scheme MUST be `ui://`; `mimeType` MUST be `text/html;profile=mcp-app`; payload in `text` (UTF-8 HTML5) or `blob` (base64).
  - Resource `_meta.ui` keys:
    - `csp`: `{ connectDomains?, resourceDomains?, frameDomains?, baseUriDomains? }`
    - `permissions`: `{ camera?, microphone?, geolocation?, clipboardWrite? }`
    - `domain?: string` (host-specific dedicated origin hint)
    - `prefersBorder?: boolean`
- **Display modes:** `"inline"` | `"fullscreen"` | `"pip"`. v1 supports `["inline", "fullscreen"]` (`fullscreen` opens the view uncapped in theuth's right-hand panel or a modal overlay on narrow viewports).
- **`ui/initialize` response shape (`McpUiInitializeResult`):**
  ```json
  {
    "protocolVersion": "2026-01-26",
    "hostInfo": { "name": "theuth", "version": "<platform::version>" },
    "hostCapabilities": {
      "openLinks": {},
      "serverTools": { "listChanged": false },
      "serverResources": { "listChanged": false },
      "logging": {},
      "sandbox": { "csp": { "connectDomains": [], "resourceDomains": [] } }
    },
    "hostContext": {
      "toolInfo": { "id": "<call_id>", "tool": { "name": "...", "inputSchema": {} } },
      "theme": "dark",
      "styles": {
        "variables": {
          "--color-background-primary": "light-dark(#e8dcc8, #12100e)",
          "--color-text-primary": "light-dark(#1a1612, #e8dcc8)",
          "--color-border-primary": "light-dark(#d4c4a8, #2a241c)",
          "--font-sans": "ui-sans-serif, system-ui, sans-serif",
          "--border-radius-md": "0.75rem"
        }
      },
      "displayMode": "inline",
      "availableDisplayModes": ["inline", "fullscreen"],
      "containerDimensions": { "width": 720, "maxHeight": 2000 },
      "locale": "en-US",
      "timeZone": "UTC",
      "platform": "desktop",
      "deviceCapabilities": { "touch": false, "hover": true }
    }
  }
  ```

| Direction | Kind | Method | v1 behavior |
|---|---|---|---|
| View → Host | Request | `ui/initialize` | Handshake; returns `McpUiInitializeResult` |
| View → Host | Notification | `ui/notifications/initialized` | Gates all subsequent Host → View traffic |
| Host → View | Notification | `ui/notifications/tool-input-partial` | Best-effort `jsonrepair` from `ToolCallProgress` |
| Host → View | Notification | `ui/notifications/tool-input` | Complete tool `arguments`, sent once before result |
| Host → View | Notification | `ui/notifications/tool-result` | Full `CallToolResult` (`content`, `structuredContent`, `_meta`, `isError`) |
| Host → View | Notification | `ui/notifications/tool-cancelled` | `{ reason }` on user abort, timeout, or error |
| Host → View | Notification | `ui/notifications/host-context-changed` | Theme flips, display mode changes, container resizes |
| View → Host | Notification | `ui/notifications/size-changed` | `{ width?, height }` auto-resizes inline frame |
| View → Host | Request | `ui/open-link` | Activation-gated `http(s)` external open |
| View → Host | Request | `ui/request-display-mode` | Switches `inline` ↔ `fullscreen`; `pip` returns current mode |
| View → Host | Request | `tools/call` | Proxied to same server if `"app"`-visible, risk/approval-gated |
| View → Host | Request | `resources/read` | Proxied to same server, ReadOnly policy, size-capped |
| View → Host | Notification | `notifications/message` | Logged; `error`+ surfaced in frame error chip |
| View ↔ Host | Request | `ping` | Health check (`result: {}`) |
| Host → View | Request | `ui/resource-teardown` | Sent before unmount with 500 ms grace |
| Proxy ↔ Host | Notification | `ui/notifications/sandbox-proxy-ready`, `ui/notifications/sandbox-resource-ready` | Web host double-iframe proxy only |

**Out of scope for v1:** `pip` display mode; `ui/message` and `ui/update-model-context` (omitted from `hostCapabilities`, see §9 Q3); `ui.permissions` (`camera`, `microphone`, `geolocation`, `clipboardWrite` never granted); `ui.domain` custom subdomains; post-`2026-01-26` draft additions (`ui/download-file`, app-provided `tools/list` & Host→App `tools/call`, `ui/notifications/request-teardown`); `@json-render/mcp` `render-image` (Satori/PNG); multiple UI resources per tool response.

## 3. Host half

### Discovery and caching

1. **Capability advertisement:** `McpClientHandler::get_info` (`crates/tools/src/mcp/client.rs:255-260`) adds `io.modelcontextprotocol/ui` via `rmcp`'s `ClientCapabilities::builder().enable_tasks().enable_extensions_with(...)`.
2. **Tool metadata & visibility:** After `service.list_all_tools()` (`crates/tools/src/mcp.rs:3853`), `Running` inspects each `rmcp::model::Tool`'s `meta` (`_meta.ui.resourceUri`, fallback `_meta["ui/resourceUri"]`, and `_meta.ui.visibility`).
   - Tools whose `visibility` omits `"model"` (e.g. `["app"]`) are omitted from `ListTools` so the LLM never sees them, per SEP-1865. They remain registered internally on `ToolRegistry` with `model_visible: false, app_callable: true` so every `tools/call` from a view still runs through `ToolRegistry`'s risk/policy/approval pipeline.
   - Tools whose `visibility` includes `"app"` (default when omitted) are indexed per server in `Running.app_tools`.
3. **`resources/read` & cache:** When a model invokes a tool carrying `_meta.ui.resourceUri` (or opportunistically in the background once a connected, non-`Gate::Off` server completes `list_all_tools`), the `Mcp` actor fetches `service.read_resource(uri)`, verifies `uri.starts_with("ui://")`, `mime_type == "text/html;profile=mcp-app"`, and decoded payload ≤ 10 MiB, and parses `_meta.ui` (`csp`, `prefersBorder`). Decoded HTML and validated metadata are cached in memory per `(server, uri)` (LRU 32 entries / 64 MiB) and invalidated on server reconnect or `notifications/resources/list_changed`.

### Rendering path per platform

- **Desktop (macOS WKWebView, Windows WebView2, Linux WebKitGTK) & iPad/iPhone (iOS WKWebView):** Served via the existing `theuth-page` custom URI scheme (`crates/desktop/src/pages.rs`), extended with `PageProfile::McpApp(McpAppCsp)`. The UI invokes `page_put(key, html, { kind: "mcp_app", csp })` and frames `<iframe sandbox="allow-scripts allow-forms" src={url} />`. `theuth-page` already runs on both desktop and mobile builders (`crates/desktop/src/lib.rs:94-95`): `theuth-page://localhost/<token>` on macOS/iOS/Linux and `http://theuth-page.localhost/<token>` on Windows/Android. On iOS/iPad/Android, `McpAppFrame` wraps the iframe in `crates/desktop/ui/src/lib/page-weight.ts` (`mountPolicy`, `constrainedDevice`, `useNear`) so heavy views tap-to-load and off-screen views defer, preventing WKWebView jetsam.
- **Web (`!isTauri()`, relay-served or dev browser):** Implements SEP-1865's double-iframe sandbox proxy. `crates/relay/src/web.rs` serves a minimal `/mcp-sandbox.html` on a distinct sandbox origin (see §9 Q4). The chat mounts `<iframe sandbox="allow-scripts allow-same-origin" src="https://<sandbox-origin>/mcp-sandbox.html">`; on `ui/notifications/sandbox-proxy-ready`, the host posts `ui/notifications/sandbox-resource-ready` (`{ html, csp }`), and the proxy mounts the inner `<iframe sandbox="allow-scripts allow-forms">` with the constructed CSP `<meta>` and relays all non-`sandbox-*` JSON-RPC traffic. In local `vite dev` without a second origin, falls back to single-iframe `srcdoc` + `<meta http-equiv="Content-Security-Policy">` (same `isTauri()` branch as `HtmlPage.tsx:162-164`).

### Lifecycle and reuse of `page-bootstrap.ts` / inline-page sandbox

```mermaid
sequenceDiagram
  autonumber
  participant M as "Model / Agent Loop"
  participant E as "Engine (Mcp + ToolRegistry)"
  participant S as "MCP Server"
  participant U as "Chat UI (McpAppFrame)"
  participant F as "Sandboxed Iframe (theuth-page)"
  participant H as "Human (Approval Card)"

  M->>E: Invoke MCP tool (has _meta.ui.resourceUri)
  E->>S: tools/call + resources/read("ui://...")
  S-->>E: CallToolResult + HTML (_meta.ui.csp)
  E->>E: Persist snapshot (html_sha256, structuredContent, server binding)
  E-->>U: ToolCallFinished (with mcp_app ref)
  U->>F: page_put(key, html, McpAppCsp) -> mount iframe
  F->>U: ui/initialize (protocolVersion: "2026-01-26")
  U-->>F: McpUiInitializeResult (hostCapabilities, hostContext, theme vars)
  F->>U: ui/notifications/initialized
  U->>F: ui/notifications/tool-input (args)
  U->>F: ui/notifications/tool-result (content, structuredContent, _meta)
  F->>U: ui/notifications/size-changed ({ height })
  Note over F,U: User clicks action inside MCP App
  F->>U: tools/call ({ name, arguments })
  U->>E: RPC mcp_app_call_tool(session, call_id, name, arguments)
  E->>E: Verify same server, visibility includes "app", Gate != Off, no secrets
  E->>H: ApprovalRequested (if Risk/Policy/always_ask requires Ask)
  H-->>E: ApprovalResolved (Allow)
  E->>S: tools/call
  S-->>E: CallToolResult (vault-redacted)
  E-->>U: CallToolResult
  U-->>F: JSON-RPC result (matching id)
```

- **Handshake & streaming:** On `ToolCallPending`, if the tool's `ui://` resource is already cached, `McpAppFrame` mounts early and, once `ui/notifications/initialized` arrives, streams best-effort `jsonrepair`'d `ToolCallProgress` args via `ui/notifications/tool-input-partial`. When `ToolCallStarted` arrives, `ui/notifications/tool-input` is delivered once; on `ToolCallFinished`, `ui/notifications/tool-result` carries `content`, `structuredContent`, `_meta`, and `isError` (or `ui/notifications/tool-cancelled` if aborted).
- **Reusing `page-bootstrap.ts` without injecting `BOOTSTRAP_JS`:** Unlike raw `.html` artifacts (`HtmlPage.tsx`), MCP App views bundle `@modelcontextprotocol/ext-apps` (or speak JSON-RPC natively) and manage their own `<head>`, so we do **not** inject `BOOTSTRAP_JS` into MCP App HTML. Instead we reuse: `page-bootstrap.ts` parsers (`readSizeChanged`, `readOpenLink`, `sanitizeVariables`, `result`), `page-theme.ts` (`useHtmlPageTheme` + `pageThemeFor` extended with a mapper to SEP-1865's `--color-background-*`, `--color-text-*`, `--color-border-*`, `--color-ring-*`, `--font-*`, `--border-radius-*`, `--shadow-*` keys via `light-dark(...)`), `HtmlPage.tsx` sizing (`MIN_HEIGHT = 80`, `MAX_HEIGHT = 2000`, `RESERVE = 240`, `MeasuredContext` recall, hover toolbar, error chip), and `ToolRunCard.tsx` (`isDeliverable` returns `true` for any tool entry with `mcp_app` so it never folds into collapsed tool runs).
- **Failure & fallback UI:** If `resources/read` fails, returns the wrong MIME type, exceeds 10 MiB, or the iframe never sends `ui/initialize` within 10 s, the card degrades gracefully to the normal expandable `PlainTool` output (`ToolOutput.content`) with a muted status line (`App view unavailable · <reason>`). `notifications/message` errors appear in the hover toolbar's error chip (capped at 20 × 500 chars).
- **Non-GUI channels (Slack, Telegram, Signal, TUI):** Unchanged—per SEP-1865, every UI-enabled tool returns meaningful `content` text, so text channels render `ToolOutput.content` normally and ignore `mcp_app`.
- **Teardown:** On unmount, `McpAppFrame` sends `ui/resource-teardown`, waits up to 500 ms for a reply (ignoring failures), removes its `message` listener, and calls `pageDrop(key)`.

### History and replay on chat reopen

`HistoryEntry::Tool` (`crates/agent/src/lib.rs:4394-4412`) persists only `result: Option<(String, bool)>` (text truncated for display) and omits `structuredContent` and `_meta`. To replay MCP Apps when a chat is reopened:

- Store fetched HTML blobs content-addressed at `<data_dir>/mcp/app-cache/<sha256>.html` (deduplicated across calls and sessions, garbage-collected on session delete).
- Add a `mcp_app_views` table in `sessions.sqlite` (`crates/agent/src/store.rs`) keyed by `(session_id, call_id)` storing `{ server, remote_tool, resource_uri, html_sha256, csp_json, prefers_border, content_json, structured_json, meta_json, is_error }`.
- Attach a lightweight `mcp_app: Option<McpAppRef>` (`{ server, resource_uri, html_sha256, prefers_border, csp_domains_count }`) to `AgentEvent::ToolCallFinished` and `HistoryEntry::Tool`. The UI fetches the HTML and result payload on demand over RPC `mcp_app_get_view(session, call_id)` (works locally and through `theuth-relay`, like `get_attachment`).
- On reopen, the iframe mounts from the cached HTML and replays `tool-input` (`HistoryEntry::Tool.args`) + `tool-result` (stored `content_json`, `structured_json`, `meta_json`). Live `tools/call` works if the server is still connected; if offline or removed, the snapshot still renders and `tools/call` returns JSON-RPC `-32000 ("MCP server disconnected")`.

## 4. Security model

- **Iframe sandbox:** Always `<iframe sandbox="allow-scripts allow-forms">` (`HtmlPage.tsx:227`) plus HTTP response header `Content-Security-Policy: sandbox allow-scripts allow-forms; ...` (`crates/desktop/src/pages.rs:44-51`). Never `allow-same-origin`, `allow-top-navigation`, `allow-popups`, `allow-modals`, or `allow-downloads`. `allow=""` (no camera, microphone, geolocation, or clipboard-write in v1).
- **CSP construction from `_meta.ui.csp`:** Assembled in Rust inside `crates/desktop/src/pages.rs` (never accepted as a raw CSP string from JS). Every entry in `connectDomains`, `resourceDomains`, `frameDomains`, and `baseUriDomains` is validated: must be `https://` or `wss://` with a valid host and optional port, optional single leading `*.` subdomain wildcard, no path/query/fragment/userinfo, and no `[;\r\n\s'"]` or bare `*`. Non-conforming entries are dropped and logged.

| Directive | Default (`_meta.ui.csp` omitted) | With declared domains |
|---|---|---|
| `sandbox` | `allow-scripts allow-forms` | `allow-scripts allow-forms` (immutable) |
| `default-src` / `object-src` / `form-action` | `'none'` | `'none'` (immutable) |
| `script-src` / `style-src` | `'self' 'unsafe-inline'` | `+ resourceDomains` |
| `img-src` / `font-src` / `media-src` | `'self' data:` | `+ resourceDomains` |
| `connect-src` | `'none'` | `connectDomains` (else `'none'`) |
| `frame-src` | `'none'` | `frameDomains` (else `'none'`) |
| `base-uri` | `'none'` | `baseUriDomains` (else `'none'`) |

  Response headers retain 120 §4.2's invariants: `Content-Type: text/html; charset=utf-8`, `X-Content-Type-Options: nosniff`, `Cache-Control: no-store`, `Referrer-Policy: no-referrer`, `X-DNS-Prefetch-Control: off` (when `connectDomains` is empty), and **no** `Access-Control-Allow-Origin`.
- **Origin isolation:** `CSP: sandbox` assigns every mount a unique opaque (`null`) origin; `page_put` generates a fresh 128-bit random token (`pages.rs:98`), never `call_id`. Views share no cookies, `localStorage`, or IndexedDB with each other, `tauri://localhost`, or `asset://localhost`. Host `message` listeners require `event.source === frame.contentWindow` (`HtmlPage.tsx:94`).
- **Allowed page → host requests & same-server binding:** Only `ui/initialize`, `ping`, `ui/notifications/initialized`, `ui/notifications/size-changed`, `notifications/message`, `ui/open-link` (`^https?://` + `document.activeElement === frame && navigator.userActivation?.isActive !== false`, `HtmlPage.tsx:187-188`), `ui/request-display-mode`, `tools/call`, and `resources/read` are accepted. For `tools/call` and `resources/read`, the UI calls engine RPC `mcp_app_call_tool(session, call_id, remote_tool, args)` / `mcp_app_read_resource(session, call_id, uri)`. The engine looks up `server` strictly from `mcp_app_views(session, call_id)`—neither iframe nor UI can choose a server—and enforces:
  1. `server` is connected and admitted for `session` (checking guarded environment allowlists `ov.guarded`/`ov.mcp_servers` in `crates/tools/src/mcp.rs:916-951` and session profile loadouts / `mcp_hidden` in `crates/tools/src/registry.rs:5228-5246`).
  2. For `tools/call`: `remote_tool` exists on `server`, its `_meta.ui.visibility` includes `"app"` (or is omitted), and its `mcp/config.yaml` gate (`crates/tools/src/mcp.rs:450-455`) is not `Gate::Off`.
  3. `args` contains no `{{secret:...}}` or `{{env_file:...}}` placeholders (rejected before dispatch so an untrusted view can never trigger vault expansion).
- **Risk policy & approval cards:** Verified `tools/call` requests enter `ToolRegistry::invoke` (`crates/tools/src/registry.rs:5219-5310`) with risk from `risk_of(&state.gates, server, tool)` (`crates/tools/src/mcp.rs:3863-3868`: `mcp/config.yaml` per-tool → per-server → MCP `readOnlyHint`/`destructiveHint` via `risk_from_hints` `:736-743`, defaulting to `Risk::Mutating`). `ToolRegistry` enforces `session_env_paused`, session risk caps, `env_read_only`, `tools.always_ask` (`mcp:<server>`), `tools.policy` (`crates/tools/src/lib.rs:959-987`: default `read_only: allow`, `mutating: ask`, `destructive: ask`), and publishes `ApprovalRequested` (`crates/tools/src/approval.rs:111`) so the user sees the normal approval card in chat (labeled `MCP App · <server>`). `resources/read` runs under `Risk::ReadOnly`, capped at 5 MiB. Outputs pass `Vault::redact` before returning to the iframe.
- **Rate limits:** Engine enforces per-`(session, call_id)` limits: max 10 `tools/call` / 10 s, max 2 concurrent in-flight calls, and max 1 pending `ApprovalRequested` card at a time (excess returns JSON-RPC `-32000 "rate limited"`). `notifications/message` caps at 20 lines × 500 chars (`page-bootstrap.ts:15-16`).
- **What a page can never do:** Call tools or read resources on another MCP server; invoke any theuth native, builtin, or plugin tool (`shell`, `write_file`, `secret_*`, `add_mcp_server`); read or expand vault secrets; read local files or `asset://localhost`; inspect parent DOM or RPC tokens; navigate top-level or open non-`http(s)` links; bypass `Gate::Off`, profile loadouts, or active environment fences.
- **Unapproved or disabled servers:** Adding a server via `add_mcp_server` is `Risk::Destructive` (`crates/tools/src/mcp/tools.rs:70`, default `Ask`). If a server is `Gate::Off` (`mcp.rs:446`), awaiting OAuth (`state.login`, `mcp.rs:1433`), blocked by an active environment or profile loadout, or its tool call was denied, no `resources/read` occurs and no iframe mounts.

## 5. Server half (`crates/mcp-server`)

`crates/mcp-server` serves one `Catalog` over loopback HTTP (`127.0.0.1:7788`, `http.rs`), `t mcp` stdio (`Bridge`, `catalog.rs:1150-1200`), and the public share edge (`edge.rs`). Adding MCP App support updates all three transports at once:

- **Capabilities & resources:** `server_info()` (`catalog.rs:1071-1075`) enables `.enable_resources()` alongside `.enable_tools()`. Both `Catalog` and `Bridge` implement `ServerHandler::list_resources` and `read_resource` (`rmcp 3.8.0`), serving one resource:
  ```json
  {
    "uri": "ui://theuth/json-render.html",
    "name": "theuth_json_render",
    "description": "Interactive renderer for theuth's 57-component json-render catalog",
    "mimeType": "text/html;profile=mcp-app",
    "_meta": { "ui": { "csp": {}, "prefersBorder": false } }
  }
  ```
  Because the compiled HTML is embedded via `include_str!`, `Bridge` (`t mcp`) serves `list_resources`/`read_resource` locally with zero extra engine RPCs and zero external CSP domains (`csp: {}`).
- **The `render_ui` tool:** Added to `Catalog::table()` (`catalog.rs:323`) with `ToolAnnotations::read_only(true)` and `_meta.ui`:
  ```json
  {
    "name": "render_ui",
    "description": "Render an interactive visual using theuth's json-render catalog. Components: <catalog_compact>",
    "inputSchema": {
      "type": "object",
      "required": ["spec"],
      "properties": { "spec": "<surface::catalog::catalog_schema>", "title": { "type": "string" } }
    },
    "annotations": { "readOnlyHint": true, "destructiveHint": false },
    "_meta": { "ui": { "resourceUri": "ui://theuth/json-render.html", "visibility": ["model", "app"] } }
  }
  ```
  - **Input schema & prompt:** Generated from `surface::catalog::catalog_schema()` (`crates/surface/src/catalog.rs:75-77`, adding `surface = { workspace = true }` to `crates/mcp-server/Cargo.toml`), filtered to the 57 supported components; the description embeds `surface::catalog::catalog_compact()` (`:65-72`) so external LLMs stay in lockstep with `crates/surface/src/spec.rs`.
  - **Validation & dual output:** `Catalog::dispatch` validates `spec` via `surface::validate` (`crates/surface/src/validate.rs:43`). Invalid specs return `isError: true` with located `SpecError` paths so the calling model can self-correct. Valid specs return:
    - `structuredContent`: `{ "spec": <validated Spec>, "title": <optional> }` (consumed by the iframe via `ui/notifications/tool-result`).
    - `content`: `[ContentBlock::text(fallback)]` rendered by `surface::render::spec_lines(&spec, 80)` (`crates/surface/src/render.rs:25`) flattened to plain text so non-App MCP clients see readable tables, metrics, and ASCII/adjacency diagrams instead of raw JSON.
  - **Stdio parity:** Extend `McpCallResult` (`catalog.rs:1052-1057`) with `#[serde(default, skip_serializing_if = "Option::is_none")] pub structured_content: Option<Value>` so `Bridge` forwards `structuredContent` through `mcp_server_call`.
- **Bundled `ui://theuth/json-render.html`:** Built from a dedicated Vite entry in `crates/desktop/ui` (`mcp-app.html`, `src/mcp-app/main.tsx`, `vite.mcp-app.config.ts` with `vite-plugin-singlefile`, matching `vercel-labs/json-render/examples/mcp/vite.config.ts`) and emitted to `crates/mcp-server/assets/json-render.html` by `justfile` before `cargo build`. `crates/desktop/ui/package.json` already pins `@json-render/core` and `@json-render/react` (`^0.20.0`), so only `@modelcontextprotocol/ext-apps` and `vite-plugin-singlefile` are added. The view uses `@modelcontextprotocol/ext-apps` (`App`, `applyHostStyleVariables`, `applyDocumentTheme`), listens to `ontoolinputpartial` (via `surface/streaming.ts`), `ontoolinput`, and `ontoolresult`, and renders with `@json-render/react` + a standalone `surface/registry-mcp.tsx` that replaces Tauri/store hooks (`useScopedDisclosure` → local React state, `useSnapshot` → `false`, external links → `app.openLink()`, copy → `navigator.clipboard` with graceful fallback).
- **Included catalog components (57 of 62) & size:**
  - **Included (57):** All 38 core UI/data/code/diagram components (`Card`, `Stack`, `Grid`, `Separator`, `Heading`, `Text`, `Badge`, `Alert`, `Table`, `KeyValueList`, `Metric`, `MetricGrid`, `Progress`, `Bars`, `Timeline`, `Checklist`, `Tabs`, `Accordion`, `Graph`, `Sequence`, `Steps`, `Callout`, `Code`, `Diff`, `Excerpt`, `Tree`, `Glossary`, `Quote`, `Image` [inline `data:image/` only under zero-egress CSP], `LinkList`, `Tags`, `Gauge`, `Sparkline`, `Heatmap`, `Person`, `FileList`, `Kanban`, `Calendar`), all 4 ELK diagrams (`StateMachine`, `Entities`, `Swimlane`, `GraphDelta`), all 8 charts (`BarChart`, `LineChart`, `ScatterChart`, `RadarChart`, `Waterfall`, `Funnel`, `Gantt`, `Quadrant`), and all 7 part-of-whole/misc views (`Treemap`, `Sankey`, `Venn`, `Loop`, `Layers`, `Journey`, `Fishbone`).
  - **Excluded (5):** `Model3D` and `Scene3D` (pull `three` + `@react-three/fiber` ~900 KB+ and depend on local theuth artifact IDs); `ActionButton`, `StreamControls`, `ResultBanner` (Deck-only controls, inert outside Decks, `catalog.ts:328`).
  - **Size:** With plain monospace `<code>` in `Excerpt` (skipping `shiki` grammars), the self-contained HTML is **~280 KB raw (~90 KB gzip)** without `elkjs`, or **~1.8 MB raw (~450 KB gzip)** with `elkjs` bundled (recommended; see §9 Q2).

## 6. Reuse table

| Existing code | What it gives |
|---|---|
| `crates/tools/src/mcp/client.rs:255-260` | `McpClientHandler::get_info` (`ClientCapabilities::builder().enable_tasks()`) — add `io.modelcontextprotocol/ui` |
| `crates/tools/src/mcp.rs:417-478,736-743,3850-3965` | `Gates` (`mcp/config.yaml`), `risk_from_hints`, `risk_of`, `list_all_tools`, `McpTool`, `EnvMcpPool` env guards |
| `crates/tools/src/registry.rs:3110-3240,5219-5310` | `ToolRegistry::invoke` & policy checks (`tools.policy`, `always_ask`, env read-only, secret checks) |
| `crates/tools/src/approval.rs:111-246` | `Approval` actor, `ApprovalRequested` / `ApprovalResolved` wire events & chat approval cards |
| `crates/agent/src/store.rs` & `crates/agent/src/lib.rs:4394-4412` | `sessions.sqlite` store and `HistoryEntry::Tool` / `AgentEvent::ToolCallFinished` |
| `crates/desktop/src/pages.rs:18-207` | `theuth-page` custom URI scheme (macOS/iOS/Linux/Windows/Android), `PageProfile`, token LRU, strict headers |
| `crates/relay/src/web.rs` | `--web` static server for relay-hosted web UI (hosts `/mcp-sandbox.html` on sandbox origin) |
| `crates/desktop/ui/src/lib/page-bootstrap.ts:24-51,298-320` | `sanitizeVariables`, `readSizeChanged`, `readOpenLink`, `readConsole`, `result` JSON-RPC helpers |
| `crates/desktop/ui/src/lib/page-theme.ts:16-102` | `useHtmlPageTheme`, `pageThemeFor` live dark/light token resolution |
| `crates/desktop/ui/src/lib/page-weight.ts:13-61` | `pageWeight`, `constrainedDevice`, `mountPolicy` (iOS/iPad/Android WKWebView jetsam guard) |
| `crates/desktop/ui/src/components/chat/HtmlPage.tsx:28-240` | Height clamping (`80..2000`), `MeasuredContext` recall, link user-activation gate, error chip |
| `crates/desktop/ui/src/components/chat/ToolRunCard.tsx:41-44` & `MessageTool.tsx:102-160` | Deliverable detection (never fold into tool runs) and per-tool card dispatch |
| `crates/mcp-server/src/catalog.rs:323,1050-1200` | `Catalog` + `Bridge` (`ServerHandler` over HTTP, stdio, and `edge.rs`), `Vault::redact_value`, `Audit` |
| `crates/surface/src/{catalog,validate,render}.rs` | `catalog_schema`, `catalog_compact`, `validate`, and `spec_lines` text fallback |
| `crates/desktop/ui/src/components/chat/surface/{catalog.ts,registry.tsx,parse.ts,streaming.ts}` | All 57 json-render React components, Zod schemas, repair parser, and streaming partial spec builder |

## 7. Pieces and sizes

| # | Task | Est. LOC | Depends on |
|---|---|---|---|
| T1 | **Engine host discovery & resource cache:** advertise `io.modelcontextprotocol/ui`, parse `_meta.ui` (`resourceUri`, `visibility`), hide non-`model` tools from `ListTools`, fetch/validate/cache `ui://` resources (`crates/tools/src/mcp.rs`, `mcp/client.rs`, `lib.rs`). | ~320 | — |
| T2 | **Engine app-tool proxy, approvals & history snapshot:** `mcp_app_views` table in `sessions.sqlite` + `<data_dir>/mcp/app-cache` blob store, `McpAppRef` on `ToolCallFinished`/`HistoryEntry::Tool`, RPCs `mcp_app_get_view`, `mcp_app_call_tool`, `mcp_app_read_resource` routed through `ToolRegistry::invoke` with same-server binding, secret rejection, and rate limits (`crates/tools/src/registry.rs`, `crates/agent/src/{lib,loop_,store}.rs`, `crates/mcp-server/src/rpc.rs`). | ~450 | T1 |
| T3 | **Desktop/iOS dynamic CSP profile:** add `PageProfile::McpApp(McpAppCsp)` with strict origin validation and CSP header builder in `crates/desktop/src/pages.rs` + `crates/desktop/ui/src/lib/pages.ts`. | ~180 | — |
| T4 | **UI host frame & web sandbox proxy:** `mcp-app-bridge.ts` (SEP-1865 handshake, streaming partial input, tool-result, display-mode, teardown, `tools/call` + `resources/read` RPC wiring), SEP-1865 theme mapper in `page-theme.ts`, `McpAppFrame.tsx` (desktop/iOS + web double-iframe proxy in `crates/relay/src/web.rs` + `page-weight.ts` guard), wire into `MessageTool.tsx` & `ToolRunCard.tsx`. | ~520 | T2, T3 |
| T5 | **Server half HTML bundle:** standalone `src/mcp-app/main.tsx`, `registry-mcp.tsx` (57 components), `vite.mcp-app.config.ts` (`vite-plugin-singlefile`), `justfile` step writing `crates/mcp-server/assets/json-render.html`. | ~260 | — |
| T6 | **Server half MCP tool & resource:** add `render_ui` tool (`surface::validate` + `surface::render::spec_lines` fallback), `list_resources` / `read_resource` for `ui://theuth/json-render.html`, and `McpCallResult.structured_content` on `Catalog` & `Bridge` (`crates/mcp-server/src/catalog.rs`, `Cargo.toml`). | ~240 | T5 |
| T7 | **Tests:** Rust unit + security tests (CSP origin validator, same-server isolation, `"app"` visibility, `Gate::Off`, approval flow, secret rejection, `render_ui` validation/fallback), vitest bridge & `McpAppFrame` lifecycle tests, and end-to-end smoke with `@json-render/mcp` example server + Claude Desktop / Cursor against `t mcp`. | ~480 | T1–T6 |

Total: ~2,450 LOC across 7 parallelizable tasks (`T1→T2`, `T3`, and `T5→T6` can proceed concurrently).

## 8. What the user does

**Target: nothing beyond connecting a server.**

- **Host half:** Connect any MCP server as today (Settings › MCP or `add_mcp_server`). Its MCP App views render inline in chat automatically on desktop, web, iPad, and iPhone.
- **Server half:** Enable theuth's MCP server (Settings › MCP, `t mcp`, or MCP share edge) as today. External MCP Apps clients automatically discover `render_ui` and `ui://theuth/json-render.html`.

**Exceptions (intentional safety/device boundaries):**
1. When an embedded MCP App triggers a `Mutating` or `Destructive` `tools/call` (or any tool on an `always_ask` server), the user clicks Allow/Deny on theuth's normal approval card.
2. On iPhone/iPad/Android, views exceeding `page-weight.ts` thresholds (> 512 KB or nested iframes) show a one-tap **Load** button to protect the WebView from iOS jetsam.
3. If Q1 below opts into per-server consent for external `connectDomains`/`frameDomains`, the user approves a server's declared egress domains once.

## 9. Open questions for the owner

1. **External CSP domains (`connectDomains` / `frameDomains`) on third-party MCP Apps:** Honor valid `https://`/`wss://` domains declared in `_meta.ui.csp` automatically once the server is connected (with audit logging), or prompt once per `(server, origin)`?
   - **Recommendation:** Honor declared `resourceDomains`, `connectDomains`, and `frameDomains` automatically for already-connected servers with a visible domain indicator in the hover toolbar and an opt-in "strict offline" toggle in Settings › MCP—zero extra prompts for normal use.
2. **Bundling `elkjs` in `ui://theuth/json-render.html`:** Including `elkjs` gives full 57-component parity (`Graph`, `StateMachine`, `Entities`, `Swimlane`, `GraphDelta`) at ~1.8 MB raw (~450 KB gzip); omitting those 5 shrinks the bundle to ~280 KB raw (~90 KB gzip).
   - **Recommendation:** Bundle `elkjs`. MCP hosts fetch `ui://` once per session and cache it, and architecture/state/ER diagrams are theuth's highest-value visuals for external clients.
3. **`ui/message` and `ui/update-model-context` in v1:** Support in v1 behind an explicit user confirmation banner, or defer to v1.1?
   - **Recommendation:** Defer both to v1.1. v1 delivers full interactive server-backed apps via `tools/call` without opening a prompt-injection channel from third-party views into the agent's conversation loop.
4. **Web client (`!isTauri()`) sandbox origin:** Serve `/mcp-sandbox.html` on a distinct subdomain/origin in `theuth-relay` for full SEP-1865 double-iframe CSP header isolation, or ship `srcdoc` + `<meta>` CSP first?
   - **Recommendation:** Ship the separate sandbox origin in `theuth-relay` for production web builds, keeping `srcdoc` + `<meta>` CSP only as the local `vite dev` fallback.
5. **Exposing `render_ui` on `t mcp --session <id>` (`crates/theuth/src/mcp.rs`):** Should ACP harness subagents also see `render_ui`, or only external clients on `crates/mcp-server`?
   - **Recommendation:** External clients (`crates/mcp-server`) only in v1—ACP sessions running inside theuth already emit ```` ```json-render ```` fences that theuth renders natively without an iframe.
