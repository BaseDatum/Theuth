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

Expected: zero matches in `crates/` and `sdk/` (only `docs/design/255-imsg-plan.md` and `docs/tasks/imsg/*` discuss the licence split).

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
