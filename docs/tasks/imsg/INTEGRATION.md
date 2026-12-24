# Group A Integration Guide: Generic Plugin Channel Surface (`theuth`)

**Target Integrator:** `omp` Opus (macOS machine 333)
**Branch:** `plan-imsg` (based on `bd/main` `4f2ab27e0`)
**Scope:** Group A ONLY — generic, licence-neutral plugin channel primitives in `theuth`.

> **LICENCE BOUNDARY — READ FIRST**
> Do **NOT** read, inspect, clone, compile, or modify `/Users/sky/Develop/skymoore/theuth-imessage-plugin` or `/Users/sky/Develop/ehmo/imsg`. Those repositories carry `MITNC-1.0` (Section 2 excludes Anthropic/Claude). Verify Group A strictly inside the `theuth` repository using the licence-neutral mock channel plugin below. Group B is verified separately by a non-Anthropic (`agy` Gemini) integrator.

---

## 1. Pre-Flight Hygiene Check

Verify no `imsg` dependency or iMessage-specific code leaked into `theuth` crates or UI:

```bash
git status --short
rg -n "imsg|iMessage|imessage" crates/ sdk/
```

Expected: zero matches in `crates/` and `sdk/` (only `docs/design/257-imsg-plan.md` and `docs/tasks/imsg/*` discuss the licence split).

---

## 2. Regenerate TypeScript Bindings & Verify Compilation

Because `crates/plugins/src/types.rs` added `PlacementKind::Settings`, `SettingsSection`, `GrantKey::Channel`, `GrantKey::SecretsAccess`, `ChannelGrant`, and `SecretsGrant`, regenerate `ts-rs` bindings first:

```bash
just ts
```

Check `git diff crates/desktop/ui/src/rpc/bindings/` to confirm `method.plugins.output.ts` now includes:
- `'settings'` on `PlacementKind`
- `section?: SettingsSection | null` on `PlacementInfo`
- `'channel' | 'secrets_access'` on `GrantKey`
- `channel?: ChannelGrant | null` and `secrets?: SecretsGrant | null` on `Capabilities`

Now compile and run Rust unit tests across every touched crate:

```bash
cargo test -p agent -- user::tests
cargo test -p plugins
cargo test -p signal -p slack -p telegram -p whatsapp -- user::tests
cargo test -p tui -- components::plugins::tests
cargo test --manifest-path sdk/rust/Cargo.toml
cargo check --workspace
```

Now run Desktop UI type-checking and tests:

```bash
cd crates/desktop/ui
bun run typecheck
bun test src/components/settings/PluginSettingsTab.test.tsx src/components/settings/Plugins.test.ts src/lib/plugins.test.ts
```

---

## 3. Live End-to-End Verification (Licence-Neutral Mock Channel Plugin)

Prove the full Group A channel-plugin surface end-to-end on macOS machine 333 using a tiny temporary Python mock channel plugin (deleted after verification):

1. Create `/tmp/echo-channel/plugin.yaml` and `/tmp/echo-channel/main.py` declaring:
   - `capabilities: [input, { channel: { name: echo-channel, label: "Echo Channel", icon: message-square } }, { secrets: { prefix: "plugin.echo-channel." } }]`
   - `placements: [{ id: settings, kind: settings, section: channels, icon: message-square, label: "Echo Channel", status: true, format: openui }]`
   - `subscribe: [{ topic: agent.events, types: [TurnStarted, TextDelta, TurnFinished], deltas: true }]`
   - Actions: `ask_token` calling `secret/request` for `plugin.echo-channel.token`, then `secret/get` + `secret/delete`; `sim_inbound` calling `input` with `{ text: "ping from echo", from: "alice@example.com", chat: "dm" }`.
   - Request handler `channel/deliver` echoing back `{ "delivered": true, "where": "echo-channel: alice@example.com" }`.
2. Start theuth headless/desktop and install + approve:
   ```bash
   t plugin check /tmp/echo-channel
   t plugin install /tmp/echo-channel
   t plugin approve echo-channel
   ```
   **Expected output of `t plugin check`:**
   - Install card includes:
     - `[read_only] Adds a Settings › Channels tab`
     - `[mutating] Registers as user channel \`echo-channel\` (\`message_user via=echo-channel\`)`
     - `[destructive] May request, read, store and delete vault secrets under \`plugin.echo-channel.*\``
3. Open **Settings › Channels** in the desktop app:
   - Confirm **Echo Channel** appears as a tab at `/settings/plugin-echo-channel`.
   - Click **Ask Token** in the panel → confirm the native masked `SecretRequestCard` appears inline under `Credentials requested`! Enter a test value and click **Store** → confirm the plugin receives `status: "stored"`, reads it via `secret/get`, and deletes it via `secret/delete` without the value ever appearing in `t plugin logs echo-channel`.
4. Trigger inbound message (`sim_inbound`) and verify:
   - A new session receives `"ping from echo"` with `ChannelOrigin { via: Plugin, chat: Dm, from: Some("echo-channel: alice@example.com") }`.
   - Assistant's reply streams through `agent.events` back to `echo-channel`.
5. Ask the agent to call `message_user(text="hello out of band", via="echo-channel")`:
   - **Expected tool output:** `delivered via echo-channel: alice@example.com`.
6. Disable or uninstall `echo-channel` (`t plugin disable echo-channel`):
   - Call `message_user(text="test", via="echo-channel")` → **Expected tool error:** `no user channel named echo-channel`.
7. Remove `/tmp/echo-channel`.

---

## 4. Known Risks & Things to Watch During Integration

1. **Conn timeout on `channel/deliver`**: `Conn::request` in `crates/plugins/src/host.rs` uses `PluginsConfig.request_timeout_ms` (default 10s). If Lane A2 needs `channel/deliver` to survive slower attachment uploads (60s), verify whether `Conn` enforces `self.timeout` internally — if so, add a tiny `pub async fn request_with_timeout(&self, method, params, timeout)` on `Conn` in `host.rs` (4 lines) during integration.
2. **Existing `grants.yaml` HMAC compatibility**: Verify `grants.rs::tests::roundtrip_verifies` and `handwritten_grant_does_not_verify` pass unchanged — `#[serde(default, skip_serializing_if = "Option::is_none")]` on `Capabilities.channel` and `Capabilities.secrets` guarantees old MACs stay valid.
3. **Wire parity tests (`crates/theuth/tests/`)**: Run `cargo test -p theuth` to confirm no wire snapshot or schema fixture drifted unexpectedly (we added zero new RPC methods on `PluginsApi`, only optional fields on existing output structs).
4. **Canonicalizing `data_dir` on macOS**: On macOS `/var` is a symlink to `/private/var`. Ensure `broker::validate_input_files` canonicalizes BOTH `data_dir` and the file path before `starts_with` so temp-dir tests under `/var/folders/...` pass cleanly.
5. **TUI / Desktop icon resolution**: Verify `SettingsPage.tsx` handles navigating to `/settings/plugin-<name>` before `plugin_list` finishes loading (shows fallback cleanly, then renders the panel once `usePluginPlacements('settings')` populates).

---

## Integration result (2026-12-24)

Integrator: omp Opus 5.5, worktree `theuth-integ-1224`, on top of bd/main 0c204d30b, machine 333. Group A (theuth side) only:
the licence-restricted plugin repository and branches b1/b2/b3 were not read or touched. The hygiene grep (`imsg|iMessage|imessage`
in `crates/ sdk/`) finds nothing from this work; the only hit, `crates/computer/native-apps.md`, predates it.
Merged `plan-imsg` 39021cf81, then `imsg-l1` 83c63bca7, `-l2` fa8755494, `-l3` 24d8c7536 (clean merges, no `todo!()` left).

### Integration changes

- **Design number**: `255-imsg-plan.md` became `docs/design/257-imsg-plan.md` (255 = orgtag, 256 = modelcat). Every `design 255` / `255 §n` /
  `255 Dn` reference in the imsg files (code comments and docs) now says 257.
- **`channel/deliver` timeout**: `Conn::request` enforces `request_timeout_ms` (10 s) internally, so L2's outer
  `tokio::time::timeout(60 s, conn.request(…))` could never reach 60 s. The new `Conn::request_with_timeout(method, params, timeout)` in
  `crates/plugins/src/host.rs` is the same request path with its own deadline (`request_with` delegates to it). `PluginUserSink::deliver`
  now uses it with `max(request_timeout_ms, CHANNEL_DELIVER_TIMEOUT = 60 s)`. New test
  `host::tests::request_with_timeout_outlives_the_connection_default`.
- **`validate_input_files`**: already canonicalizes both `data_dir` and each file before `starts_with` (macOS `/var` → `/private/var`).
  The lane test runs under the macOS temp dir and passes, so no change was needed.
- **Test fix**: `actor::tests::channel_clashes_detects_duplicate_channel_name` was a sync `#[test]` building a `PluginsActor` (which
  spawns on Tokio, so it panicked with "no reactor running"). It is now `#[tokio::test]`; its assertions are unchanged.
- The stale "Owner: Lane A2" / "Frozen contract for Lane A3" headers are gone.

### Checks

| Check | Result |
|---|---|
| `just wire-schema-accept` + `just ts-desktop` | `openrpc-v1.json` +200 / −2: the `settings` placement kind with `section: SettingsSection` (`channels`/`plugins`), the `channel` and `secrets_access` grant keys, and `ChannelGrant`/`SecretsGrant` on capabilities. The −2 is the reworded `PlacementKind` description. `methods.json` unchanged (no new RPCs). |
| `cargo test -p plugins` | 110 + 1 + 8 passed (after the tokio::test fix) |
| `cargo test -p agent --lib user::tests` | 6 passed |
| `cargo test -p signal -p slack -p telegram -p whatsapp user::tests` | 4 + 7 + 2 + 3 passed |
| `cargo test -p tui components::plugins` | 6 passed |
| `cargo test -p schedule --lib --no-run` (its test `CaptureSink` implements `UserSink`) | compiles |
| `cargo test` in `sdk/rust` | 2 passed. `cargo clippy` there reports 4 `type_complexity` lints that already exist on main at the same lines; sdk/rust is not in the workspace or CI, so left as is. |
| `cargo clippy -p plugins -p agent -p signal -p slack -p telegram -p whatsapp -p tui -p schedule --tests --no-deps -- -D warnings` | clean |
| `bun run check` | 0 errors |
| vitest `PluginSettingsTab.test.tsx`, `Plugins.test.ts`, `lib/plugins.test.ts`, `components/plugins/*` | all pass except `PluginSurface.test.ts > json-render renders through the chat renderer`, which fails identically on bd/main 0c204d30b (checked in a clean worktree); imsg does not touch it |
| vitest whole desktop UI | 964/965 files, 7770/7771 tests (the one failure is the json-render test above) |

### Live demonstration (isolated engine `--data-dir /tmp/imsg-demo-*`, RPC 127.0.0.1:47661, every `THEUTH_*` env var unset)

The mock plugin `/tmp/echo-channel` (Python SDK) is the runbook's: `input`, `channel: {name: echo-channel}`,
`secrets: {prefix: plugin.echo-channel.}`, plus `call: {tools: [message_user]}` so it can trigger step 5 itself. It has a `settings` placement
in `channels` and returns `{"delivered": true, "where": "echo-channel: alice@example.com"}` from `channel/deliver`.

1. `t plugin check /tmp/echo-channel`. The install card includes:
   ```
   [read_only] Adds a Settings › Channels tab
   [mutating] Registers as user channel `echo-channel` (`message_user via=echo-channel`)
   [destructive] May request, read, store and delete vault secrets under `plugin.echo-channel.*`
   ```
   `t plugin install` → `awaiting approval`. Approved with `plugin_approve(name, manifest_sha256, code_sha256)`, the RPC behind the
   desktop's Approve button (`t plugin approve` needs a real TTY, and `script` passed EOF before the `y`). Plugin log: `approved via desktop`, `state: running`.
   Editing `main.py` later raised a `code_changed` card that needed approval again, as designed.
2. Settings › Channels shows an **Echo Channel** tab at `/settings/plugin-echo-channel` next to Signal/Slack/Telegram/WhatsApp/Mail,
   rendering the plugin's panel (status "Echo Channel · N delivered", buttons Ask Token / Simulate inbound / Send out).
3. **Ask Token** (a real click, since OpenUI actions require an `activation`): the masked SecretRequestCard appears inline under
   "CREDENTIALS REQUESTED" ("Echo Channel token: plugin.echo-channel.token"). After typing a value and pressing **Store**, the plugin logged
   `secret/request -> {"status": "stored", "stored": [{"name": "plugin.echo-channel.token", "version": 1}]}`,
   `secret/get -> length=20` (the plugin read the 20-character value), and `secret/delete -> {"deleted": true}`. The value occurs
   0 times in the plugin log, the engine log and engine stdout.
4. **Simulate inbound** → `input -> {"session": "01a2aa64-a3cb-…"}`. `load_session` shows the turn "ping from echo" with
   `channel: {"via": "plugin", "chat": "dm", "from": "echo-channel: alice@example.com"}`. No model is configured in the demo engine,
   so no assistant reply streamed back.
5. **Send out** → the plugin's `message_user(text="hello out of band", via="echo-channel")` reached the plugin as
   `channel/deliver <- {"channel": "echo-channel", "fallback": false, "sessions": [...], "origin": "session … · plugin: echo-channel", "text": "hello out of band", "files": []}`.
   Tool output: **`delivered via echo-channel: alice@example.com`**.
6. With `plugin_set_enabled("echo-channel", false)`, a second mock plugin (`echo-caller`, `call: message_user` only) calling
   `message_user(text="test", via="echo-channel")` got the tool error **`no user channel named echo-channel`**. The Echo Channel tab is
   gone from Settings › Channels.
7. `/tmp/echo-channel` and `/tmp/echo-caller` were removed.
