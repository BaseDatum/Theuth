# 237 — theuth's MCP server over the edge

Status: building (2026-12-04). Owner request: "make it easy to host the theuth MCP server over the edge, with a nice setup to copy a security code — a good user experience."

## What and why

theuth already serves its own tools over MCP (design 158 §12, `crates/mcp-server`): streamable HTTP on `127.0.0.1:7788/mcp` with a bearer token (`mcp.server.token`), plus `t mcp` over stdio. That only reaches clients on the same machine. A phone, a laptop elsewhere, or a cloud agent (Claude Code on another box, Cursor, Codex) cannot reach it.

theuth also publishes local things at public https URLs through the user's share edge (design 210, tun.zip). But `PortGuard` refuses theuth's own ports, and `access: password` is a browser cookie gate that MCP clients cannot pass.

This design adds one press — **Expose over the edge** — that gives the owner a public MCP URL and a security code (bearer token), with copy buttons and ready-to-paste client setup, rotate, revoke, expiry and live status.

## How it works

It follows the design 231 `Source::Receiver` precedent: an in-process handler on a reserved sub-label. The edge does not change, because it is blind TLS passthrough.

```
MCP client ──TLS──▶ edge (SNI only) ──QUIC──▶ engine (TLS terminates)
   Authorization: Bearer thmcp_…          Proxy::handle → Source::Mcp
                                           → share::mcp::handler()   (no Gate, no PortGuard)
                                           → mcp_server::edge::EdgeMcpHandler
                                               constant-time bearer check, 429 limiter,
                                               rmcp StreamableHttpService (allowed_hosts=[public host],
                                               no browser Origin), Catalog(transport "edge")
```

- **Share row:** `source = "mcp"`, `host = mcp.<name>.<domain>`, `access = public` at the share gate (auth is the bearer token, checked per request), `interstitial = false`. The public URL is `https://mcp.<name>.<domain>/mcp`. Every other path returns 404.
- **Name:** uses the owner's primary held name, or the `name` passed. With no held name it follows `share_publish`'s normal allocation. `publish_precheck` (sharing on, edge configured and attached, terms accepted) runs **before** consent and before any token is minted (rule: claim paths check terms before consent).
- **Label `mcp`:** reserved. `share_publish` refuses it, and the random label draw skips it.
- **Expiry:** `1h | 8h | 24h | 7d`, default `8h`, counted from live. It stops on expiry like any temporary share. Not resumed across restarts in this version. "No expiry" is future work.
- **Stop all:** `share_stop("all")`, sharing switched off and expiry all stop the MCP share. Unlike the webhook receiver, this is an interactive data-access exposure.
- **Token:** `thmcp_` + 64 lowercase hex (32 bytes from the OS CSPRNG). It is stored engine-local with `vault.set_local_secret("mcp/edge-token")`, so it never replicates and two machines never collide. It is registered with the vault redactor (`remember_external` or equivalent) so tool output scrubs it. It is held in memory as `Zeroizing<String>`.
  - Disable/revoke deletes the token. The next enable mints a new one.
  - Rotate mints a new token while the share stays live, and cancels the edge service's `CancellationToken` so every remote session on the old token drops at once.
- **Auth check:** `Authorization: Bearer <token>` is compared with `subtle::ConstantTimeEq`.
  - Missing or wrong token: `401` with `WWW-Authenticate: Bearer realm="theuth"`.
  - More than 20 failures a minute from one IP (/64 for v6): `429`.
  - A request with an `Origin` header: `403` (no browser access).
  - The loopback server's token check also moves to constant time.
- **Audit:** calls are logged to `server-audit.jsonl` with `transport: "edge"`. They show in Settings › Serve over MCP › Recent calls.
- **Independent of loopback:** the edge MCP needs neither `mcp_server.enabled` nor port 7788.

## Who may do what

| Action | Who |
|---|---|
| enable, rotate, reveal token | owner human press only (`share::receiver::OwnerPress::from_rpc`); an agent, MCP, ACP or forwarded peer is refused |
| status | owner audience |
| disable/revoke | owner audience, never gated (turning exposure off is always allowed) |

All `mcp_edge_*` methods stay **out of** `SETTINGS_FORWARDABLE`, like the other token-bearing `mcp_server_*` methods.

## Wire contract (frozen — both lanes code to this verbatim)

RPC methods on `McpApi` (`crates/mcp-server/src/rpc.rs`): positional JSON-RPC params, `audience = "owner"`.

| method | params | result |
|---|---|---|
| `mcp_edge_status` | – | `McpEdgeStatus` |
| `mcp_edge_enable` | `expiry: "1h"\|"8h"\|"24h"\|"7d" \| null` (null = `8h`), `name: string \| null` | `McpEdgeEnabled` |
| `mcp_edge_disable` | – | `McpEdgeStatus` |
| `mcp_edge_rotate_token` | – | `McpEdgeToken` (error if not enabled) |
| `mcp_edge_reveal_token` | – | `McpEdgeToken` (error if not enabled) |

```ts
export type McpEdgeState = 'off' | 'pending' | 'live' | 'offline'
// off: no MCP share on this engine. pending: published, waiting for cert/mount.
// live: mounted and reachable. offline: share exists but the edge tunnel is down.

export interface McpEdgeStatus {
  state: McpEdgeState
  host: string | null            // "mcp.sky.tun.zip"
  url: string | null             // "https://mcp.sky.tun.zip/mcp"
  engine: string | null          // hosting engine id
  share_id: string | null
  expires_ms: number | null      // unix ms; null when off or not live yet
  live_ms: number | null
  token_preview: string | null   // "thmcp_a1b2…" — never the full token
  last_call_ms: number | null    // newest audit line with transport "edge"
  sharing_enabled: boolean       // share_settings enabled
  edge_configured: boolean       // an edge is chosen
}

export interface McpEdgeEnabled { status: McpEdgeStatus; token: string }   // token returned once
export interface McpEdgeToken   { token: string; token_preview: string }
```

- **Share source JSON:** `Source` gains the unit variant `"mcp"`. The existing variants are `{port} | {dir} | "receiver"`.
- **Errors:** RPC error messages are human sentences the UI can toast. Terms not accepted must surface through the same error code/shape `share_publish` already uses, so the UI's existing `useShareError()` opens the Terms prompt.
- **Events:** no new topics. `share.changed@1` (with `share.source === "mcp"`) and `share.status@1` drive the UI.

## UI

**Settings › Tools › Serve over MCP** (`Mcp.tsx`) gets a new section, `McpEdgeSection`, between the local server section and "Recent calls". No new settings tab: both categories are at the 7-tab cap.

- **Off:**
  - A one-line explanation: "Reach theuth's tools from any MCP client, anywhere, with a security code."
  - An expiry chip group: 1h, **8h**, 24h, 7d.
  - A primary **Expose over the edge** button.
  - If public sharing is off or no edge is set, an inline hint with a button to Settings › Sharing › Public shares.
- **Pending / live / offline:**
  - A status dot and word, the expiry countdown, and when the last call was made.
  - Public URL in monospace with **Copy**.
  - Security code, masked (`thmcp_a1b2••••`), with **Reveal** (auto-hides after 20 s and on unmount; the value lives only in component state), **Copy** (`copySecret`, clipboard cleared after 60 s) and **Rotate**.
  - A client setup picker: Claude Code · Claude Desktop · Cursor · Codex. It shows a preview with the token masked. **Copy setup** fetches the token on press and copies the full snippet with `copySecret`.
  - **Turn off** (destructive, no extra confirmation).
- **Right after enable:** the token from `McpEdgeEnabled` is shown revealed once, with a hint "Copy it now or reveal it later here."

**Settings › Sharing › Public shares** gets a compact "Public MCP server" row: its state, the URL with Copy, an **Expose** or **Stop** button, and "Set up clients →", which goes to Serve over MCP. In `store/public-shares.ts`, `source === "mcp"` is labelled "MCP server" and counts as temporary, so the status-bar pill and tray LIVE count show it.

**Snippets** (`<url>` and `<token>` substituted):

```
claude mcp add --transport http theuth <url> --header "Authorization: Bearer <token>"
```
```json
{ "mcpServers": { "theuth": { "type": "http", "url": "<url>", "headers": { "Authorization": "Bearer <token>" } } } }
```
Cursor: same JSON under `mcpServers` (no `type`).
```toml
[mcp_servers.theuth]
url = "<url>"
http_headers = { Authorization = "Bearer <token>" }
```

## Checks

- **Rust:** `cargo test -p share`, `cargo test -p mcp-server`, `cargo test -p agent --lib rpc_machines`, then `just wire-schema-accept` and `just ts-desktop-from-fixtures`.
- **UI:** in `crates/desktop/ui`, run `bunx vitest run` on the touched test files and `bunx tsc --noEmit`.

## Open questions

- "No expiry" under a reserved held name, resumed across restarts.
- A per-client token list (several codes, revoke one) instead of a single code.
- A read-only tool profile for the edge (expose only read tools).
