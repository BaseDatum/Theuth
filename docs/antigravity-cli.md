# Antigravity CLI (`agy acp`) & Harness-Native Mid-Turn Steering

This note documents theuth's first-class support for Google's built-in
Antigravity CLI ACP server (`agy acp`, Antigravity CLI ≥ 1.5.5) and
harness-native mid-turn steering (`SteerMode::Native`).

## What Changed

### 1. Unified Antigravity Detection (`crates/acp/src/antigravity.rs`)
All Antigravity recognition now flows through a single entrypoint,
`acp::antigravity::detect(Probe { .. }) -> Option<Variant>`, which distinguishes:

- **`Variant::Cli`** — built-in `agy acp` inside Antigravity CLI (≥ 1.5.5
  recommended; ACP added in 1.5.0).
  - Matched by command `agy` / `antigravity` with arg `acp`, `agentInfo.name`
    `"Antigravity ACP Server"` (as reported by `agy acp` 1.5.20), or
    `agents.yaml` keys `agy` / `antigravity`.
  - Default `Reports`: `permission: true, turn_end: true, session_load: true`
    (matching its real `initialize` capabilities: `loadSession: true`,
    `sessionCapabilities.{load,resume,list,close,additionalDirectories}`,
    deduplicated permission prompts, and turn-end completion).
  - Default steer mode: `SteerMode::Native` when supported (CLI ≥ 1.5.0), else
    `SteerMode::Queue`.
- **`Variant::Legacy`** — standalone `agy_acp_server.par` /
  `agy_acp_server(.exe)` (e.g. 1.5.2 from the ACP registry).
  - Matched by command ending in `agy_acp_server(.par|.exe)`, `agentInfo.name`
    `"antigravity-acp"`, or `agents.yaml` key `antigravity-acp` (when the
    command itself is not `agy acp`).
  - Default `Reports`: conservative all-`false` (`Reports::default()`).
  - Default steer mode: `SteerMode::Queue` (legacy `session/cancel` stalls).

Precedence when multiple signals are present: explicit `command` + `args` wins
over `agentInfo`, which wins over `agents.yaml` key. A migrated
`antigravity-acp` entry pointing at `/opt/homebrew/bin/agy` with `args: [acp]`
is therefore recognised as `Variant::Cli`.

### 2. Model-ID Normalisation
Legacy Antigravity `models.availableModels` exposes effort-suffixed ids such as
`gemini-4-neon-high`, `gemini-4-neon-xhigh`, or `claude-opus-5-5-low`, while
`agy acp`'s `session/set_config_option` exposes base model ids (`gemini-4-neon`,
`claude-opus-5-5`) alongside a separate `thought_level` option (`low`,
`medium`, `high`, `xhigh`).

Before `session/set_config_option` (both during `Harness::connect` and live
`Harness::set_config_option` / `Harness::check_option`), Antigravity model
values pass through `antigravity::normalize_model_for_options`, which strips
effort suffixes (`-minimal`, `-low`, `-medium`, `-high`, `-xhigh`, `-extra`,
`-max`) so suffixed ids are never sent on the wire. Literal server values that
have no bare base option (such as `gpt-oss-120b-medium`) are preserved when
explicitly listed by the server's `model` config option.

### 3. Registry Install & Non-Destructive Migration (`crates/acp/src/registry.rs`)
- **`/acp add antigravity-acp`**:
  - When `agy` ≥ 1.5.5 is already on `PATH` (or when the registry itself ships
    an `agy acp` distribution), `registry::install` creates a CLI entry with
    `command: <absolute path to agy>` (preserving Homebrew symlink paths like
    `/opt/homebrew/bin/agy` rather than versioned Caskroom paths),
    `args: ["acp"]`, and `Variant::Cli` default `Reports`.
  - When `agy` is missing or older than 1.5.5, the legacy `agy_acp_server.par`
    binary download/extract path continues to work unchanged with
    `Variant::Legacy` defaults.
- **Migration hint (`registry::suggest_migration`)**:
  - Inspects `agents.yaml` entries and checks for `agy` ≥ 1.5.5 on `PATH`.
  - When a legacy `agy_acp_server.par` entry exists alongside an installed CLI,
    `list_acp` surfaces an upgrade hint in `EntryInfo::description` (keeping
    `EntryInfo::status` intact for `"ok"` / `"login required: …"` UI checks).
  - theuth **never** auto-rewrites the user's `agents.yaml`.

#### Migrating an Existing `antigravity-acp` Entry
1. Install or upgrade Antigravity CLI to ≥ 1.5.5 (e.g. `brew install --cask antigravity-cli` or `brew upgrade`) and confirm `agy --version` and `agy acp --help`.
2. Ensure you are signed in (`agy` interactively or `agy acp --login`).
3. Either re-add via `/acp remove antigravity-acp` followed by `/acp add antigravity-acp`, or edit `<data_dir>/acp/agents.yaml` to point at `agy`:
   ```yaml
   antigravity-acp:
     command: /opt/homebrew/bin/agy
     args: [acp]
     description: Google Antigravity CLI (built-in ACP server)
   ```
   (Remove any legacy `steer: queue` and all-false `reports:` overrides if you
   want the CLI defaults.)

## Harness-Native Mid-Turn Steering (`crates/acp/src/steer_native.rs`)

`SteerMode` now has three variants: `native` (default), `interrupt`, and
`queue`.

When a peer message arrives while a harness turn is in flight and the harness
supports native steering, theuth delivers the steer without sending
`session/cancel`:

| Harness | Detection at `initialize` | Wire Mechanism | Notes |
|---|---|---|---|
| **Codex** (`codex-acp` ≥ 2.12) | `InitializeResponse._meta.steering.supported == true` | `_session/steering` request | Sends `{ sessionId, prompt: [{type:"text", text}], _meta: { steering: { idleBehavior: "promptRequired" } } }`. Active `session/prompt` stays open; if `promptRequired` returns (race with turn end), submits via `session/prompt`. |
| **Claude Code** (`claude-agent-acp` ≥ 0.113) | `InitializeResponse._meta.steering.supported == true` (preferred) | `_session/steering` request | Same pre-standard steering extension as `codex-acp`. |
| **Claude Code** (older v1 builds) | `agentCapabilities._meta.claudeCode.promptQueueing == true` | Concurrent `session/prompt` | Queues behind the active turn without cancelling. |
| **Antigravity CLI** (`agy acp` ≥ 1.5.0) | `agentInfo.name == "Antigravity ACP Server"` and version ≥ 1.5.0 | Concurrent `session/prompt` | `agy` finishes the current tool call and steers the active turn with combined usage; `AcpChild` tracks the newest prompt id so the earlier prompt settling accumulates tokens without closing the turn early. |
| **Antigravity legacy** (`agy_acp_server.par`) | `Variant::Legacy` | Not supported | Unset `steer:` defaults to `queue`. |
| **Other harnesses** (`omp`, `opencode`, unknown) | None advertised | Fallback to `interrupt` | `SteerMode::Native` falls back to `session/cancel` + re-prompt when unsupported. |

### Resolution Rules
- Explicit `steer: queue` → always queues until the turn ends.
- Explicit `steer: interrupt` → always uses `session/cancel` + re-prompt.
- Explicit `steer: native` → uses detected native mechanism when supported;
  falls back to `interrupt` when unsupported.
- Omitted `steer:` → `native` when supported; otherwise `queue` for Antigravity
  legacy (and pre-1.5.0 CLI), and `interrupt` for all other harnesses.
