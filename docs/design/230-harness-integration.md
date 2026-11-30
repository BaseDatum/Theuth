# 230 — External Harness Integration & Per-Harness Plugins

Status: **Approved · In Progress** · 2026-11-29 · extends `design/75-acp.md`, `design/158-mcp-server.md`, `design/193-session-tools.md`.

## 1. Goals

Make external ACP coding harnesses — **omp** (Oh My Pi), **Claude Code** (`@agentclientprotocol/claude-agent-acp`), **Antigravity** (`agy_acp_server` / `agy acp`), and **Codex** (`@agentclientprotocol/codex-acp`) — first-class `theuth` agents:

1. **First-class top-level and child sessions**: Owners can launch any configured ACP harness directly from the new-session picker (not only as a spawned subagent), with full transcript rendering, images, model/effort switching, steering, and restart durability.
2. **Unified `theuth` MCP surface**: Grow `t mcp --session <id>` from its 9-tool child shim into the primary workspace tool server (merging the 44-tool engine data catalogue, peer messaging, subagent spawning, tasks, knowledge, docs/boards, notebooks, UI presentation, web search/scrape, schedules, code index, and secret placeholders) scoped to the calling session's identity and policy.
3. **Structured bidirectional telemetry & context via per-harness plugins**: Ship a lightweight, embedded plugin for each harness (`claude-code`, `codex`, `omp`, `antigravity`) that injects session collaboration instructions/skills and forwards lifecycle events (session start, tool calls, subagents, permission waits, turn completion) back to the engine via `t hook` — improving stall detection and subagent visibility without brittle transcript scraping and without polluting standalone interactive sessions.

---

## 2. Phases (P0–P4)

| Phase | Scope | Key Deliverables |
|---|---|---|
| **P0** | Package refresh (no code) | Bump `claude-agent-acp` `0.108.0 → 0.113.0` (subagent turn-end & MCP-over-ACP fixes, `/plugin`); `brew upgrade omp opencode` (`19.3.0`, `2.4.x`); add `codex` entry (`npx -y @agentclientprotocol/codex-acp@2.12.1`, bundling Codex `0.172`); set `skills_dir: .claude/skills` on `claude-acp`; keep `agy_acp_server` `1.5.2` (evaluate built-in `agy acp` ≥ `1.5.5` later). |
| **P1** | Rust ACP `3.6.0 → 5.6.1` | Upgrade the ACP Rust crate on wire v1: `schema::v1` → `v1::schema`, `Client.v1()`, typed v1 connection, drop `unstable_subagents` feature flag. Enables stable subagents, `mcp/message` attribution, and session options/status/title. |
| **P2** | Unified `theuth` MCP server | Grow `t mcp --session <id>` (server name `theuth`): merge the 44-tool `mcp_server::Catalog`; add `send_message` (any peer), `discover_peers`, `spawn_subagent`, tasks, knowledge, docs/boards, notebooks, `show`/`app`/`show_*`, web search/scrape, schedules, code index, installed MCP servers, and secrets-by-placeholder. Exclude native file/shell/PTY, owner-only, and dreaming-only tools by default; gate computer control, Home Assistant, and router as opt-in per session. Use ACP 5.x `mcp/message` attribution when present, `--session` otherwise. Tailor `ServerConfig.instructions` and default `send_message` target to top-level vs. child sessions. |
| **P3** | Top-level harness sessions | New-chat harness picker (Native + `list_acp` on target engine) with harness model/effort lists; forward effort, skills, notebook, and `PeerScope::Owner` in `create_session{harness}`; hide incompatible options (endless memory, private, advisor) and the 22 native-only controls in the UI; forward image attachments, steer mode (`InputQueued`/withdraw), `/model` and `/effort` → `set_harness_option`; map fork/title/archive where ACP 5.x supports them; add harness glyphs (including Antigravity); drop the `c.parent IS NOT NULL` fallback in `midprompt_acp_children`. |
| **P4a** | Engine hook ingest & plugin loader | Inject standard `THEUTH_*` env vars into every ACP harness process; implement `t hook` CLI and `harness_hook` RPC; embed `assets/harness-plugins/**` in the binary, extract on spawn to `<data_dir>/harness-plugins/<name>/` (content-hash updated), and load per harness gated by `agents.yaml` `plugin: bool` (default `true`). |
| **P4b** | Harness plugins & docs | Author the four embedded plugins under `assets/harness-plugins/{claude-code,codex,omp,antigravity}/`, this design doc, and user-facing `docs/harness-plugins.md`. |

---

## 3. Shared Contract

All lanes (P2, P3, P4a, P4b) code against four fixed interfaces:

### 3.1 Environment Variables Injected into ACP Harness Processes
Every ACP harness process spawned by `theuth` receives:

| Variable | Value |
|---|---|
| `THEUTH_SESSION_ID` | Session UUID. Also acts as the activation gate for hooks/extensions (when empty or unset, plugins must no-op immediately). |
| `THEUTH_DATA_DIR` | Absolute path to the running engine's data directory (e.g. `~/.theuth`). |
| `THEUTH_BIN` | Absolute path of the running `t` executable. |
| `THEUTH_HARNESS` | The `agents.yaml` entry key (e.g. `claude-acp`, `codex`, `omp`, `antigravity-acp`). |
| `THEUTH_PARENT` | Parent session UUID for child sessions, or empty string for top-level sessions. |

### 3.2 Hook Ingest CLI & Engine RPC
Plugins forward harness lifecycle events by piping the harness's hook JSON payload on `stdin` to:

```sh
"$THEUTH_BIN" --data-dir "$THEUTH_DATA_DIR" hook \
  --session "$THEUTH_SESSION_ID" \
  --harness <claude|codex|omp|antigravity> \
  --event <EventName>
```

Guarantees:
- **Fast, non-blocking**: `t hook` always exits `0` within `2 s` and never blocks the harness if the engine is busy or unreachable.
- **Strict stdout discipline**: `t hook` prints nothing on `stdout` unless the specific harness and event expect structured JSON output (e.g. Claude Code `SessionStart` `hookSpecificOutput.additionalContext`).
- **Engine side**: `t hook` invokes RPC `harness_hook { session, harness, event, payload }`, which records the event as session activity (progress/heartbeat for stall detection, tool start/finish, subagent start/stop, approval waits, turn stop) and publishes it on the wire hub.

### 3.3 Embedded Plugin Assets, Extraction, and Per-Harness Toggle
- Source files live in the repo under `assets/harness-plugins/<claude-code|codex|omp|antigravity>/`.
- P4a embeds the directory tree into the `t` binary and extracts it on spawn into `<data_dir>/harness-plugins/<name>/`, overwriting files only when the embedded content hash changes (keeping file paths and executable bits stable so hash-based trust like Codex's `[hooks.state]` is not needlessly invalidated).
- Every `agents.yaml` entry gains `plugin: bool` (default `true`). Setting `plugin: false` disables loading the bundled plugin for that entry.

### 3.4 `theuth` MCP Server Identity
- Remains `t mcp --session <id>` with MCP server name `theuth`.
- When `THEUTH_PARENT` is empty (no parent), `ServerConfig.instructions` describes the agent as a top-level theuth session conversing with the owner.
- When the session has a parent, `ServerConfig.instructions` describes it as a child of that parent and directs it to report results/questions to its parent via `send_message` rather than asking the user directly.

---

## 4. Per-Harness Loading & Plugin Architecture

Every hook helper (`bin/theuth-hook <Event>`) is a small, executable POSIX `/bin/sh` script that exits `0` immediately when `THEUTH_SESSION_ID` is empty, suppresses `stderr`, and never fails the parent harness.

| Harness | Plugin Root | Loaded By (P4a) | Touches User Home Config? | Events Forwarded |
|---|---|---|---|---|
| **Claude Code** | `assets/harness-plugins/claude-code/` | `_meta.claudeCode.options.plugins = [{ type: "local", path }]` on `session/new` & `session/load` | **No** (strictly per-session) | `SessionStart` (passes `additionalContext` stdout through), `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SubagentStop`, `Notification` |
| **Codex** | `assets/harness-plugins/codex/` | `CODEX_CONFIG` env JSON built from `codex/codex-config.json` with `${THEUTH_PLUGIN_DIR}` substituted | **No** (except Codex's own `[hooks.state]` after one-time `/hooks` trust) | `SessionStart`, `SubagentStart`, `SubagentStop`, `PermissionRequest`, `PreToolUse`, `PostToolUse`, `Stop`, `Interrupt` (`timeout: 3`) |
| **omp** | `assets/harness-plugins/omp/` | Extra CLI args `-e <dir>/omp/theuth.ts` on `omp acp` | **No** (per-process CLI flag) | `SessionStart`, `TurnStart`, `TurnEnd`, `PreToolUse`, `PostToolUse`, `SubagentStart` (`task` + `before_subagent_spawn`), `SubagentStop` (`task`), `Stop` (`agent_end`), `SessionEnd` |
| **Antigravity** | `assets/harness-plugins/antigravity/` | Copies `<dir>/antigravity` → `~/.gemini/config/plugins/theuth/` and idempotently merges `"theuth"` entry of `antigravity/hooks.json` → `~/.gemini/config/hooks.json` | **Yes** (`~/.gemini/config/plugins/theuth/` & `"theuth"` key in `~/.gemini/config/hooks.json`, gated on `THEUTH_SESSION_ID`) | `SessionStart`, `PreToolUse`, `PostToolUse`, `Stop` |

### 4.1 Claude Code (`claude-code/`)
- **Layout**: `.claude-plugin/plugin.json` (`"name": "theuth"`), `hooks/hooks.json`, `bin/theuth-hook`, `skills/theuth-collab/SKILL.md`.
- **Why per-session `_meta.claudeCode.options.plugins` beats installing into `~/.claude/`**: Zero mutation of the user's standalone Claude Code settings or marketplace cache; trivial per-entry disable via `plugin: false`; full access to `${CLAUDE_PLUGIN_ROOT}` and Claude Code's `SessionStart` `hookSpecificOutput.additionalContext` JSON channel.
- **Stdout contract**: `bin/theuth-hook` passes `stdout` through only for `SessionStart` and discards `stdout` on all other events so no stray output is interpreted as a hook decision.

### 4.2 Codex (`codex/`)
- **Layout**: `codex-config.json`, `bin/theuth-hook`, `skills/theuth-collab/SKILL.md`.
- **Why `CODEX_CONFIG` lifecycle hooks beat legacy `notify`**: `notify` is unreliable/ignored in `codex app-server` mode (`openai/codex#13019`), whereas `codex-acp` explicitly extracts `CODEX_CONFIG.hooks` and forwards it to `codex app-server` at startup as `-c hooks=...`.
- **Schema constraints**:
  - `codex-config.json` omits root `$schema` (strict schema validators reject extra root keys).
  - `matcher: "*"` is placed only on events in Codex's matcher set (`SessionStart`, `SubagentStart`, `SubagentStop`, `PermissionRequest`, `PreToolUse`, `PostToolUse`); `Stop` and `Interrupt` omit `matcher`.
  - `Interrupt` uses `timeout: 3` (Codex caps `Interrupt` hook timeouts at 3 s).
  - `bin/theuth-hook` keeps `stdout` empty for `PermissionRequest`, `PreToolUse`, `PostToolUse`, `SubagentStop`, `Stop`, and `Interrupt` so theuth never overrides permission prompts or triggers Codex's strict JSON wire parser (`#[serde(deny_unknown_fields)]`).

### 4.3 omp (`omp/`)
- **Layout**: `theuth.ts`, `bin/theuth-hook`, `skills/theuth-collab/SKILL.md`.
- **Why an in-process TypeScript extension (`-e`) beats disk tailing alone**: `omp acp` runs `ExtensionAPI` in-process with direct access to `before_agent_start` (letting us append session instructions into `event.systemPrompt: string[]` to fix `omp#16882`) and real-time turn/tool/subagent callbacks (`turn_start`, `turn_end`, `tool_call`, `tool_result`, `before_subagent_spawn`, `agent_end`).
- **Non-blocking execution**: `theuth.ts` spawns `THEUTH_BIN` with `{ detached: true, stdio: ["pipe", "ignore", "ignore"] }`, writes the JSON payload to `stdin` with `EPIPE` ignored, unrefs the child, and arms an unref'd `1000 ms` `SIGKILL` safeguard — ensuring omp's agent loop is never delayed.
- **Typing**: Homebrew's `omp` binary does not bundle `.d.ts` files, so `theuth.ts` declares self-contained structural TypeScript interfaces matching upstream `packages/coding-agent/src/extensibility/extensions/types.ts` and `shared-events.ts`.

### 4.4 Antigravity (`antigravity/`)
- **Layout**: `plugin.json` (valid against `https://antigravity.google/schemas/v1/plugin.json`), `hooks.json` (at plugin root), `bin/theuth-hook`, `rules/theuth-session.md` (`trigger: model_decision`), `skills/theuth-collab/SKILL.md`.
- **Why global `~/.gemini/config/hooks.json` merge is needed**: `agy_acp_server` currently skips plugin-bundled `hooks.json` files and only reads `~/.gemini/config/hooks.json` (plus trusted workspace `.agents/hooks.json`). Merging only the `"theuth"` top-level key keeps user hooks untouched and is idempotent across restarts.
- **Strict protojson stdout contract**: Antigravity parses hook `stdout` strictly via `protojson`. Critically, returning `{}` from `PreToolUse` omits the required `decision` field and causes Antigravity to **hard-deny every tool call**. Both the inline gate in `antigravity/hooks.json` and `antigravity/bin/theuth-hook` therefore emit `{"decision":"allow"}` for `PreToolUse` (which defers to Antigravity's normal permission policy without auto-approving; `"auto_approve"` is never emitted) and `{}` for `SessionStart`, `PostToolUse`, and `Stop` whenever `THEUTH_SESSION_ID` is unset or `t hook` produces no stdout.
- **Structure**: Matches Antigravity's official schema — `SessionStart` and `Stop` are flat handler arrays, whereas `PreToolUse` and `PostToolUse` are grouped `{ matcher: "*", hooks: [...] }` arrays.

---

## 5. Upstream Gaps & Workarounds

| Harness | Upstream Issue / Limitation | Impact | Mitigation / Workaround |
|---|---|---|---|
| **omp** | `omp#16882` — MCP server `instructions` dropped in ACP mode | Model does not see `theuth` MCP server instructions on session start. | `omp/theuth.ts` injects theuth session instructions via `before_agent_start` (`event.systemPrompt`). |
| **omp** | `omp#18637` — `tool_approval_requested` / `tool_approval_resolved` not emitted to extensions in ACP mode | Extension cannot directly observe permission-wait start/end via extension events. | Permission waits remain visible through ACP `session/request_permission` handling in `crates/agent/src/acp_child.rs`. |
| **omp** | `omp#4854` — Extension-registered slash commands not advertised over ACP | Extension commands do not appear in ACP `available_commands_update`. | No extension slash commands are relied upon in v1; core guidance is injected via `before_agent_start` and MCP tools. |
| **omp** | `omp#19483` — `omp acp` forces `enableMCP: false` | On-disk `mcp.json` files are ignored under ACP. | `theuth` injects `t mcp --session <id>` directly through ACP `session/new.mcpServers`, which `omp acp` mounts cleanly. |
| **Codex** | `codex-acp#761` — Per-thread `session/new.mcpServers` not inherited by Codex subagents | Codex's internal subagents lack `theuth` MCP tools unless configured at plugin/config level. | Documented in `codex/skills/theuth-collab/SKILL.md` (prefer `theuth`'s `spawn_subagent` when children need `theuth` MCP tools); plugin-level MCP deferred (see §6). |
| **Codex** | Non-managed hook trust gate (`[hooks.state]` SHA-256 hash) | Codex silently skips `CODEX_CONFIG.hooks` until the user approves them once via `/hooks` (CLI) or Settings → Hooks (Desktop). Updating hook commands invalidates the hash. | Content-hash extraction in P4a avoids unnecessary rewrites; one-time `/hooks` trust step documented in `docs/harness-plugins.md`. |
| **Codex** | `openai/codex#13019` — Legacy `notify` unreliable in `app-server` mode | Turn-completion notifications dropped. | Use lifecycle hooks (`Stop`, `Interrupt`, `PermissionRequest`, `SubagentStart`/`SubagentStop`) instead of `notify`. |
| **Antigravity** | `agy_acp_server` ignores plugin-bundled `hooks.json` and `PreToolUse` `overwrite` | Installing `plugin.json` + `hooks.json` in `~/.gemini/config/plugins/theuth/` alone never fires hooks in ACP mode. | P4a idempotently merges the `THEUTH_SESSION_ID`-gated `"theuth"` block from `antigravity/hooks.json` into `~/.gemini/config/hooks.json`. |
| **Antigravity** | `#1534` — macOS first-prompt preloaded stdio MCP race (`agy` 1.5.0) | Preloaded `session/new` stdio MCP tools can intermittently be omitted from the very first `session/prompt`. | Tracked upstream; `rules/theuth-session.md` and `skills/theuth-collab/SKILL.md` remain available regardless. |
| **Antigravity** | Steering via `session/cancel` can stall `agy_acp_server`; personal-OAuth ToS §6 | Cancelling mid-turn may leave child non-resuming; consumer OAuth has autonomous-loop ToS/quota caveats. | Recommend `steer: queue` on `antigravity-acp` in `agents.yaml`; consider `GEMINI_API_KEY` / platform auth for heavy autonomous loops. |

---

## 6. Deferred Items

Explicitly out of scope for this iteration:

1. **Public marketplace publishing**: Plugins live in `assets/harness-plugins/` and are installed/updated locally by `theuth`; no Claude Code, Codex, or Antigravity marketplace listings in v1.
2. **Replacing `omp`'s JSONL disk tailer (`crates/acp/src/omp/tail.rs`) & mid-turn steering bridge**: In v1 `omp/theuth.ts` forwards events through the shared `t hook` CLI so all four harnesses share one ingest contract. Direct Unix/WS streaming and non-cancelling steering injection inside `omp/theuth.ts` are deferred to a follow-up once `harness_hook` is proven in production.
3. **Native in-process `theuth_*` tools in `omp` & `theuth_python` escape hatch**: All harnesses consume the unified P2 `t mcp --session <id>` server first; native `pi.registerTool` shortcuts and any Python runtime escape hatch remain deferred pending usage feedback.
4. **Codex `.codex-plugin/plugin.json` with plugin-level `mcp.json`**: Deferred until session-scoped authentication/attribution for plugin-level MCP across Codex subagents is designed (working around `codex-acp#761` cleanly for multi-session concurrency).
5. **Evaluating built-in `agy acp` (≥ `1.5.5`)**: Switching from `agy_acp_server.par` to `agy acp` for native `session/resume` and non-cancelling steering is deferred until `agy` is installed and validated locally.
6. **`opencode` plugin**: `opencode` already exposes rich ACP metadata (`opencode/session/child_update`) and dedicated handling in `crates/acp/src/harness/opencode.rs`; a dedicated plugin is deferred unless new gaps appear.
