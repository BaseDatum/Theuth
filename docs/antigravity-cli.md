# Antigravity CLI (`agy acp`) and harness-native mid-turn steering

This note documents how theuth supports Google's Antigravity CLI as an external
ACP harness (`agy acp`, Antigravity CLI ≥ 1.5.5 recommended; ACP landed in 1.5.0)
and the three-way `steer:` setting (`native`, `interrupt`, `queue`) that decides
what a peer message does to a harness that is busy with a turn.

Code: `crates/acp/src/antigravity.rs` (detection, defaults, model ids),
`crates/acp/src/registry.rs` (install and migration hints),
`crates/acp/src/steer_native.rs` (native steering), `crates/acp/src/agents.rs`
(`agents.yaml` entries, `Reports`, `SteerMode`).

## 1. Antigravity detection (`crates/acp/src/antigravity.rs`)

Every Antigravity check goes through one entry point,
`antigravity::detect(Probe { key, command, args, agent_name, agent_version }) -> Option<Variant>`,
which tells two servers apart:

- **`Variant::Cli`**: the built-in `agy acp` subcommand of Antigravity CLI.
  - Matched by command basename `agy` or `antigravity` with an `acp` argument,
    by `initialize.agentInfo.name` (`"Antigravity ACP Server"` as reported by
    `agy acp` 1.5.20, also `antigravity-cli`, `agy`, `agy-acp`, `agy acp`), or by
    an `agents.yaml` key of `agy` or `antigravity`.
  - Default `reports`: `permission: true`, `turn_end: true`, `session_load: true`
    (the real `initialize` answer: `loadSession: true`,
    `sessionCapabilities.{load,resume,list,close,additionalDirectories}`,
    deduplicated permission prompts, completion at turn end).
- **`Variant::Legacy`**: the standalone `agy_acp_server.par` /
  `agy_acp_server(.exe)` binary (for example 1.5.2 from the ACP registry).
  - Matched by a command whose basename is `agy_acp_server` (with `.par` or
    `.exe`), by `agentInfo.name` `"antigravity-acp"` / `agy_acp_server` /
    `agy-acp-server`, or by the `agents.yaml` key `antigravity-acp` (when the
    command itself is not `agy acp`). `agentInfo.name` `"Google Antigravity"`
    counts as `Cli` only when `agentInfo.version` is ≥ 1.5.5, otherwise `Legacy`.
  - Default `reports`: `permission: true`, `turn_end: true`,
    `session_load: false` (it cannot resume a session id).

Precedence when several signals are present: `command` + `args` win over
`agentInfo`, which wins over the `agents.yaml` key. A migrated `antigravity-acp`
entry whose command is `/opt/homebrew/bin/agy` with `args: [acp]` is therefore
recognised as `Variant::Cli`.

**Default steering for both variants is `queue`**, not `native` (see
[Steering](#harness-native-mid-turn-steering) for why). An explicit `steer:` in
`agents.yaml` always wins.

## 2. Model-id normalisation

Legacy Antigravity exposes effort-suffixed model ids in
`models.availableModels` (`gemini-4-neon-high`, `gemini-4-neon-xhigh`,
`claude-opus-5-5-low`). `agy acp` instead takes base ids (`gemini-4-neon`,
`claude-opus-5-5`) on `session/set_config_option` and exposes effort as a
separate `thought_level` option (`low`, `medium`, `high`, `xhigh`).

Before `session/set_config_option` (during `Harness::connect` and on live
option changes) the model value passes through
`antigravity::normalize_model_for_options`, which strips a trailing effort
suffix (`-minimal`, `-low`, `-medium`, `-high`, `-xhigh`, `-extra`, `-max`), so a
suffixed id is not sent on the wire. A suffixed id is kept only when the
server's own `model` option lists it and does not list the stripped base
(for example `gpt-oss-120b-medium`).

## 3. Registry install and non-destructive migration (`crates/acp/src/registry.rs`)

- **`/acp add antigravity-acp`** (terminal; the desktop equivalent is
  Settings › Harnesses):
  - When `agy` ≥ 1.5.5 is on `PATH`, `registry::install` writes a CLI entry:
    `command` is the absolute path of `agy` as found on `PATH` (so a Homebrew
    symlink such as `/opt/homebrew/bin/agy` is kept, not a versioned Caskroom
    path), `args: ["acp"]`, and `reports` set to the `Variant::Cli` defaults.
  - When `agy` is missing or older than 1.5.5 and the registry only ships the
    legacy binary, the `agy_acp_server.par` download, checksum and extract path
    runs as before and the entry gets `Variant::Legacy` defaults. If the
    registry itself ships an `agy acp` distribution, that is installed with the
    CLI defaults.
- **Migration hint** (`registry::suggest_migration`): when `agy` ≥ 1.5.5 is on
  `PATH` and `agents.yaml` still holds a legacy Antigravity entry, the harness
  list shows an upgrade hint appended to the entry's description
  (`EntryInfo::description`; `EntryInfo::status` still carries `ok` /
  `login required: …`).
- theuth **never** rewrites your `agents.yaml` on its own.

### Migrating an existing `antigravity-acp` entry

1. Install or upgrade Antigravity CLI to ≥ 1.5.5 (for example
   `brew install --cask antigravity-cli`, or `brew upgrade`) and check
   `agy --version` and `agy acp --help`.
2. Make sure you are signed in (run `agy` interactively, or use the harness's
   sign-in prompt in theuth).
3. Either run `/acp remove antigravity-acp` then `/acp add antigravity-acp`, or
   edit `<data_dir>/acp/agents.yaml` to point at `agy`:
   ```yaml
   antigravity-acp:
     command: /opt/homebrew/bin/agy
     args: [acp]
     description: Google Antigravity CLI (built-in ACP server)
   ```
   Remove any old `steer:` and all-`false` `reports:` overrides if you want the
   CLI defaults.

## Harness-native mid-turn steering (`crates/acp/src/steer_native.rs`)

`SteerMode` (the `steer:` key of an `agents.yaml` entry) has three values:
`native` (the default for every harness except Antigravity), `interrupt` and
`queue`. Two related keys sit beside it: `steer_window_ms` (messages arriving
within this window of the first share one interrupt; default 1500) and
`nudge_after_secs` / `max_nudges` (nudge a harness that streams nothing after a
message prompt; defaults 20 s and 1; `nudge_after_secs: 0` turns the watch off).

When a peer message arrives while a harness turn is in flight, theuth consults
what the harness advertised at `initialize`:

| Harness | Detected from `initialize` | Mechanism |
|---|---|---|
| **Codex** (`codex-acp` ≥ 2.12) and **Claude Code** (`claude-agent-acp` ≥ 0.113) | `_meta.steering.supported == true` (top level, or under `agentCapabilities._meta`) | `_session/steering` request: `{ sessionId, prompt: [{type:"text", text}], _meta: { steering: { idleBehavior: "promptRequired" } } }`. The active `session/prompt` stays open. If the adapter answers `promptRequired` (the turn ended in a race), the message is submitted as a normal `session/prompt`. |
| **Claude Code** (older v1 builds) | `agentCapabilities._meta.claudeCode.promptQueueing == true` and no `_meta.steering` | A concurrent `session/prompt` that queues behind the active turn without cancelling it. |
| **Antigravity CLI** (`agy acp`) | Not detected as native. `steer_native::detect` only recognises the two advertisements above, and `agy acp` 1.5.20 advertises neither. | None; see below. |
| **Others** (`omp`, `opencode`, unknown) | Nothing advertised | `native` falls back to `interrupt`. |

**Why Antigravity is not native.** The code carries a concurrent-prompt delivery
path for `agy acp` (`NativeSteer::AntigravityConcurrentPrompt`), but live testing
against `agy acp` 1.5.20 showed that a second concurrent `session/prompt`
resolves the first prompt early with `stopReason: end_turn` while the first turn
keeps running and streams its output into the second. So `detect()` does not
claim native steering for `agy acp`; it would only use native steering if the
server one day advertises `_meta.steering.supported`. Until then Antigravity
entries default to `queue`, and even an explicit `steer: native` ends up as
`interrupt`.

### Resolution rules

The configured mode is resolved against what the connected harness supports
(`steer_native::resolve_for_entry`):

| `steer:` in `agents.yaml` | Effective behaviour |
|---|---|
| `queue` | Hold the message until the turn ends. |
| `interrupt` | `session/cancel` the turn, then re-prompt at once with the message(s) and a note to resume. |
| `native` | The detected native mechanism; `interrupt` when none was detected. |
| omitted | The native mechanism when one was detected. Otherwise `queue` for Antigravity (legacy and CLI) and `interrupt` for every other harness. |

For Antigravity, the omitted case resolves to `queue` at configuration time
(`Entry::steer_for` uses `Variant::default_steer(false)` for both variants), so
`steer: native` is the only way to ask for native steering from an Antigravity
entry.
