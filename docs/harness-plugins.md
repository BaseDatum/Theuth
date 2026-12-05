# Harness Plugins

`theuth` ships bundled integration plugins for four external ACP coding harnesses — **Claude Code**, **Codex**, **omp (Oh My Pi)**, and **Antigravity**. When enabled (the default), these plugins give each harness:

- **Lifecycle telemetry & heartbeats** (`t hook` → `harness_hook` RPC): reports session start, tool activity, subagent start/stop, approval waits, and turn completion so `theuth` can detect stalls and display live activity.
- **Session context & collaboration guidance**: a `theuth-collab` skill (and harness-specific startup context or rules) teaching the agent how to use `theuth`'s MCP tools, coordinate with parent/peer sessions via `send_message`, and respect child-session rules.
- **Zero interference with standalone usage**: every hook and extension checks `THEUTH_SESSION_ID` first and exits immediately as a no-op when you run the harness interactively outside `theuth`.

---

## What Is Installed Where

On spawn, `theuth` extracts the embedded plugin assets into your data directory (default `~/.theuth`):

```text
<data_dir>/harness-plugins/
├── claude-code/
│   ├── .claude-plugin/plugin.json
│   ├── hooks/hooks.json
│   ├── bin/theuth-hook
│   └── skills/theuth-collab/SKILL.md
├── codex/
│   ├── codex-config.json
│   ├── bin/theuth-hook
│   └── skills/theuth-collab/SKILL.md
├── omp/
│   ├── theuth.ts
│   ├── bin/theuth-hook
│   └── skills/theuth-collab/SKILL.md
└── antigravity/
    ├── plugin.json
    ├── hooks.json
    ├── bin/theuth-hook
    ├── rules/theuth-session.md
    └── skills/theuth-collab/SKILL.md
```

Extraction is gated on a content hash (stamp file `<data_dir>/harness-plugins/.<name>.sha256`): files are rewritten only when the embedded content changes, `bin/*` stay executable, and files no longer shipped are removed. A harness is recognised by its `agents.yaml` key, command, args or the ACP agent name (for example `claude-acp`, `codex`, `omp`, `antigravity-acp`, `agy`), so entries need not use those exact keys.

### Hook events

| Harness | Events forwarded to `t hook` |
|---|---|
| Claude Code | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop`, `SubagentStop`, `Notification` |
| Codex | `SessionStart`, `SubagentStart`, `SubagentStop`, `PermissionRequest`, `PreToolUse`, `PostToolUse`, `Stop`, `Interrupt` |
| omp | `session_start`, `before_agent_start`, `turn_start`, `turn_end`, `tool_call`, `tool_result`, `before_subagent_spawn`, `agent_end`, `session_shutdown` (extension events in `theuth.ts`) |
| Antigravity | `SessionStart`, `PreToolUse`, `PostToolUse`, `Stop` |

For Claude Code, `SessionStart` also prints `additionalContext` telling the model its theuth session id and whether it is top-level or a child; no other event prints anything.

### Per-Harness Loading & Side Effects

| Harness | How `theuth` Loads the Plugin | Files Modified Outside `<data_dir>` |
|---|---|---|
| **Claude Code** (`claude-acp`) | Passed per-session via ACP `_meta.claudeCode.options.plugins` (`[{ type: "local", path }]`) on `session/new` and `session/load`. | **None.** Your `~/.claude/` settings and plugins are not modified. |
| **Codex** (`codex`) | Passed per-session via the `CODEX_CONFIG` JSON environment variable (built from `codex/codex-config.json` with plugin paths substituted, deep-merged over any `CODEX_CONFIG` already in the entry's `env`). | **None by `theuth`.** Codex itself writes accepted hook hashes under `[hooks.state]` in `~/.codex/config.toml` when you complete the one-time `/hooks` trust approval (see below). |
| **omp** (`omp`) | Passed per-process via `omp acp -e <data_dir>/harness-plugins/omp/theuth.ts`. | **None.** Your `~/.omp/` directory is not modified. |
| **Antigravity** (`antigravity-acp`, `agy`) | Installed to `~/.gemini/config/plugins/theuth/` (without `hooks.json`) and its `"theuth"` hook block is merged idempotently into `~/.gemini/config/hooks.json`; the first merge backs the original up to `hooks.json.bak-theuth`. | `~/.gemini/config/plugins/theuth/`, the `"theuth"` key inside `~/.gemini/config/hooks.json`, and that one-time backup. (Workaround for `agy_acp_server` ignoring plugin-bundled `hooks.json`.) Every hook is gated on `THEUTH_SESSION_ID` and returns a valid no-opinion response (`{"decision":"allow"}` for `PreToolUse`, `{}` otherwise) outside `theuth`. |

---

## Per-Harness Setup Notes

### Codex: One-Time `/hooks` Trust Step

Codex enforces SHA-256 hash trust on non-managed hooks and silently skips untrusted hooks until you approve them once:

1. Start a Codex session (either in `theuth` or interactively with `codex`).
2. Run `/hooks` in the Codex CLI (or open **Settings → Hooks** in the Codex Desktop app).
3. Review and trust the `theuth-hook` entries (`SessionStart`, `SubagentStart`, `SubagentStop`, `PermissionRequest`, `PreToolUse`, `PostToolUse`, `Stop`, `Interrupt`).

Codex stores the approved hashes under `[hooks.state.*]` in `$CODEX_HOME/config.toml` (default `~/.codex/config.toml`). Because `theuth` only overwrites extracted plugin files when their content hash changes, you only need to re-trust if a `theuth` upgrade modifies the hook command or script path.

### Claude Code: Recommended `skills_dir`

Set `skills_dir: .claude/skills` on your `claude-acp` entry in `<data_dir>/acp/agents.yaml` so `theuth`-materialised session skills land where Claude Code discovers them natively.

### Antigravity: `steer: queue`

Antigravity entries default to `steer: queue` (detected from the key, command or agent name), so a mid-turn `send_message` is held until the turn ends instead of issuing `session/cancel`, which can stall `agy_acp_server`. Set `steer:` explicitly on the entry in `<data_dir>/acp/agents.yaml` to override.

---

## Disabling a Plugin

Each entry in `<data_dir>/acp/agents.yaml` supports `plugin: bool` (default `true`). To opt out for a specific harness:

```yaml
agents:
  claude-acp:
    command: npx
    args: ["-y", "@agentclientprotocol/claude-agent-acp@0.113.0"]
    skills_dir: .claude/skills
    plugin: false
```

The setting takes effect on the next session spawn:

- **Claude Code / Codex / omp**: `theuth` stops passing the plugin option / `CODEX_CONFIG` hooks / `-e` flag immediately. No cleanup is needed.
- **Antigravity**: Setting `plugin: false` stops `theuth` from syncing the plugin on future spawns. If you also want to remove the previously installed global files from `~/.gemini/config/`, delete `~/.gemini/config/plugins/theuth/` and remove the `"theuth"` key from `~/.gemini/config/hooks.json`.

---

## Verifying Your Setup

### 1. Confirm Extracted Assets
After spawning at least one session for a harness, verify the extracted files and executable permissions:

```sh
ls -la ~/.theuth/harness-plugins/*/bin/theuth-hook
```

### 2. Validate Plugin Files Locally
You can validate the extracted (or repository) plugin files at any time:

```sh
# JSON manifests & hook configs
for f in \
  ~/.theuth/harness-plugins/claude-code/.claude-plugin/plugin.json \
  ~/.theuth/harness-plugins/claude-code/hooks/hooks.json \
  ~/.theuth/harness-plugins/codex/codex-config.json \
  ~/.theuth/harness-plugins/antigravity/plugin.json \
  ~/.theuth/harness-plugins/antigravity/hooks.json; do
  python3 -m json.tool "$f" >/dev/null && echo "OK $f"
done

# POSIX shell syntax on all hook helpers
for s in ~/.theuth/harness-plugins/*/bin/theuth-hook; do
  sh -n "$s" && echo "OK $s"
done

# Claude Code plugin manifest check (if `claude` CLI is installed)
claude plugin validate ~/.theuth/harness-plugins/claude-code

# Antigravity global hooks merge check
python3 -m json.tool ~/.gemini/config/hooks.json | grep -A3 '"theuth"'
```

### 3. Confirm No-Op Behavior Outside `theuth`
Run any hook helper with `THEUTH_SESSION_ID` unset to confirm it exits `0` immediately:

```sh
env -u THEUTH_SESSION_ID ~/.theuth/harness-plugins/claude-code/bin/theuth-hook Stop
echo "exit=$?"   # 0, empty stdout

env -u THEUTH_SESSION_ID ~/.theuth/harness-plugins/antigravity/bin/theuth-hook PreToolUse
# {"decision":"allow"}
```

### 4. Verify Live Hook Delivery
Inside a running `theuth`-managed harness session, check that `THEUTH_SESSION_ID`, `THEUTH_DATA_DIR`, and `THEUTH_BIN` are present in the process environment and trigger a tool call. You should see session activity/heartbeats update in `theuth` (or test the CLI directly against a live session UUID):

```sh
printf '{"tool_name":"smoke_test"}\n' | \
  "$THEUTH_BIN" --data-dir "$THEUTH_DATA_DIR" hook \
    --session "$THEUTH_SESSION_ID" \
    --harness claude \
    --event PreToolUse
```

---

## Troubleshooting

- **Codex hooks never fire**: Run `/hooks` in Codex and confirm the `theuth-hook` entries show as trusted (not skipped/modified).
- **Antigravity denies all tool calls**: Inspect `~/.gemini/config/hooks.json` and ensure the `"theuth"` `PreToolUse` command outputs `{"decision":"allow"}` (not `{}`). Re-run a `theuth` Antigravity session (or remove the `"theuth"` key) to repair it.
- **Hooks slow or engine restarting**: All `bin/theuth-hook` helpers suppress `stderr` and exit `0`, `t hook` caps stdin at 256 KiB and enforces a 1.5 s overall timeout, and `omp/theuth.ts` spawns detached processes with a `1 s` kill cap — hooks should never hang a harness.