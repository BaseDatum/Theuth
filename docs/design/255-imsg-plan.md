# Design 255: Generic Plugin Channel Surface & External iMessage Channel Plugin

**Status:** Planned (Contract Frozen)
**Board Task:** T-877
**Date:** 2026-12-24
**Base commit (theuth):** `4f2ab27e0` (`bd/main`)
**Upstream library:** `ehmo/imsg` pinned to rev `2c7ceb08d1b92a948482287bc84cfdd64715e891` (`v0.1.0`)

---

## 1. Scope & Motivation

The owner requested iMessage as a theuth channel using Rasty Turek's pure-Rust library [`ehmo/imsg`](https://github.com/ehmo/imsg) (board T-877), matching the ergonomics and security posture of theuth's existing channels (Signal, WhatsApp, Telegram):

- Owner sign-in / pairing with Apple ID and 2FA strictly via `secret_request`-style masked cards (never in chat, credentials in the vault only).
- Owner handle + allowed handles list + persisted thread bindings.
- Inbound iMessage messages (and attachments) routed into theuth sessions.
- Outbound agent reply streaming / turn-finished delivery back over iMessage.
- `message_user via="imessage"` out-of-band delivery (bound session first, owner fallback second, with file attachments).
- Agent status & management tools (`imessage_status`, `imessage_owner_set`, `imessage_allow`, `imessage_remove_allowed`).
- A live Settings › Channels › iMessage panel.

### 1.1 Binding Licence & Toolchain Analysis

| Check | `theuth` workspace | `ehmo/imsg` (`2c7ceb08`) | Verdict |
| --- | --- | --- | --- |
| **Licence** | `AGPL-3.0-or-later` | `MITNC-1.0` (`LicenseRef-MITNC-1.0`) | **Incompatible for in-tree bundling.** MITNC-1.0 Section 2 reserves all rights against Anthropic, PBC and its models/products (Claude, Claude Code, etc.), and Section 1 mandates flow-down to every derivative work and redistribution. Linking `imsg` into the `theuth` workspace would impose Section 2 on `theuth`'s binary and licence, and would conflict with Claude-based development/integration workflows. |
| **MSRV / Rust** | `rustc 1.100.1` (`edition = "2024"`) | Rust `1.88+` (`edition = "2021"`) | Compatible on host toolchain (`1.100.1 >= 1.88`), so Rust version alone is not a blocker — licence alone mandates the external plugin route. |
| **Build deps** | Single binary, local-first | Requires `protoc` (`prost-build = "0.13"`) | Keeping `imsg` in an external plugin also keeps `theuth`'s own build graph free of `prost-build` / `ring` / `ureq 2` version splits. |
| **Apple hardware** | Runs anywhere | One-time ~90-day Secure Enclave BAA signing during `id-register` via `scripts/baa-signer`; daily messaging is pure Rust on macOS/Linux | Handled cleanly inside the external plugin with a configurable BAA signer command/URL and `verify`/`doctor` health checks. Never touches `Messages.app`. |

### 1.2 Binding Architectural Split (Two Strict Lane Groups)

Per the desk's binding licence ruling (2026-12-24 21:20):

1. **No `imsg` code or dependency in `theuth`**: `imsg` is NEVER added to `Cargo.toml`, vendored, or named in any `theuth` crate, UI component, or contract file.
2. **Group A — `theuth` repo (`/Users/sky/Develop/skymoore/theuth-plan-imsg`, branch `plan-imsg`)**:
   - Adds ONLY **generic, licence-neutral plugin-channel primitives** extending design 216 (external plugins) so *any* external channel plugin (iMessage, Matrix, IRC, SMS, etc.) is a first-class channel in `theuth`.
   - Lanes A1–A3 live under `docs/tasks/imsg/` and are compiled and merged into `theuth` by the Claude-based (`omp` Opus) integrator.
3. **Group B — External Plugin Repo (`/Users/sky/Develop/skymoore/theuth-imessage-plugin`, standalone git repo, no remote)**:
   - Implements the `imessage` external plugin in Rust (`lang: rs`, design 216 + 255), pinning `imsg` to rev `2c7ceb08d1b92a948482287bc84cfdd64715e891`.
   - Carries `MITNC-1.0` (`LICENSE`) preserving Section 1 & Section 2 flow-down.
   - Lanes B1–B3 and `docs/tasks/INTEGRATION.md` live strictly inside `/Users/sky/Develop/skymoore/theuth-imessage-plugin`.
   - **Strict exclusion:** Group B is written, compiled, tested, and integrated **ONLY by non-Anthropic agents (`agy` Gemini)**. No Claude or Anthropic tool may read or modify it.

---

## 2. Decisions & Rationale

| # | Decision | Rationale |
| --- | --- | --- |
| D1 | **External plugin (design 216) instead of built-in crate** | Binding MITNC-1.0 licence isolation; also aligns with house rule "plugins, skills and MCP before new built-in product lines." |
| D2 | **Dynamic `UserSink::name(&self) -> &str` + `UnregisterUserSink(pub String)`** | Built-in channels used `&'static str`. External plugin channel names come from approved `plugin.yaml` manifests at runtime; changing `name()` to `&str` and `UnregisterUserSink` to `String` touches only 5 files (`agent/src/user.rs` + 4 built-in `user.rs`) with zero runtime overhead. |
| D3 | **New manifest capability `channel`** (`name`, `label`, `icon`) | Opt-in on the install card (`GrantKey::Channel`, `Risk::Mutating`). Host registers a `PluginUserSink` with `agent::UserChannels` when the plugin starts and unregisters it on stop/disable/uninstall. Built-in names (`slack`, `signal`, `telegram`, `whatsapp`) are reserved and refused at manifest validation; duplicate channel names across two plugins are refused. |
| D4 | **New manifest capability `secrets`** (namespace-locked `prefix: "plugin.<name>."`) | Design 216's `env: {{secret:NAME}}` expands once at spawn and cannot handle interactive sign-in/2FA codes or post-login token storage. A namespace-locked `secrets` capability (`secret/request`, `secret/get`, `secret/set`, `secret/delete`) lets a plugin raise native masked `SecretRequestCard`s, read back ONLY secrets under `plugin.<name>.*`, persist encrypted session material in the vault, and immediately delete ephemeral passwords/2FA codes. It can never access other vault secrets (`openai.*`, `aws.*`, other plugins). |
| D5 | **Keep masked `<Input type="password">` banned in OpenUI** | Preserves design 216 §9.4 / R10 security invariant: users never type passwords into untrusted plugin UI markup. All passwords and 2FA codes enter exclusively through theuth's native `SecretRequestCard` rendered inline in the plugin's Settings panel (and Attention Inbox). |
| D6 | **Promote `PlacementKind::Settings` with `section: channels \| plugins`** | Design 216 already reserved `kind: settings` in `RESERVED_KINDS`. Promoting it with optional `section` (`channels` or `plugins`, default `plugins`) lets any channel plugin appear natively as a tab in **Settings › Channels** at `/settings/plugin-<plugin>` with zero new RPC methods on `PluginsApi`. |
| D7 | **Extend `input` request with `files`, `chat`, `from`, `title`** | Channel plugins receive attachments, DMs vs group chats, and sender labels. `files` are strictly confined to canonicalized regular files inside `plugin-data/<plugin>/` (≤ `agent::MAX_FILE` = 100 MiB) so a plugin cannot exfiltrate arbitrary host files into an agent session. |
| D8 | **Zero new `PluginsApi` RPC methods** | Reusing existing `plugin_list`, `plugin_surfaces`, `plugin_surface`, `plugin_action`, `plugin_query`, `plugin_command`, `answer_secret`, and `plugins.ui@1` avoids wire-table churn and works automatically across desktop, web, and mobile clients. |
| D9 | **Synchronous std-thread plugin architecture in Group B** | Both `ehmo/imsg` (blocking `ureq` + TLS `Courier`) and `sdk/rust` (`std::thread`) are synchronous. Avoiding `tokio` in the plugin keeps compile time fast, binary small, and thread ownership simple (one SDK main thread + one dedicated APNs courier/listener thread + one background auth worker thread). |
| D10 | **Swappable `IMessageTransport` + `HostBridge` traits in Group B** | Matches `crates/signal` and `crates/whatsapp`: all auth, routing, commands, thread persistence, `channel/deliver`, and OpenUI generation are unit-tested offline against `MockTransport` without touching Apple servers or spending Apple IDS registration slots. |
| D11 | **Never store plaintext Apple ID passwords or 2FA codes on disk** | Password and 6-digit 2FA code are requested via `secret/request` with short suggested expiry (`5m`), consumed in memory (`Zeroizing<String>`), and deleted via `secret/delete` immediately after `login()`/`submit_2fa()` returns. Long-lived `imsg` state blobs (`client.json`, `ids_auth.json`, `push_identity.json`, `ids_cert.der`, `ids_key.der`, `msg_ec.der`, `msg_rsa.der`, `ngm_identity.json`, `direct-state.json`, `device.json`) are stored encrypted in the theuth vault under `plugin.imessage.state.*` and hydrated to `0600` runtime files only inside `THEUTH_PLUGIN_DATA/runtime/` while active, then wiped on Sign out. |
| D12 | **Protect Apple account limits** | Per `ehmo/imsg` `AGENTS.md`: never call `login()` or `register()` in retry loops; always check state / `doctor` first; always use `send_with_5032_retry` on outbound sends; surface `status=6005`/`6009` blocks clearly and stop retrying immediately. |

---

## 3. Group A: Generic Plugin Channel Surface (`theuth`)

### 3.1 `crates/agent/src/user.rs` — Dynamic `UserSink` Names

- `UserSink::name(&self) -> &str` (was `&'static str`).
- `UnregisterUserSink(pub String)` (was `&'static str`).
- `unregister_sink_on_scope_stop(rt: &runtime::Runtime, name: impl Into<String>)`.
- Updated literal strings:
  - `NO_CHANNEL`: `"no user channel: slack, signal, telegram, whatsapp and channel plugins are not running"`
  - `MessageUserTool::description`: mentions `(Slack, Signal, Telegram, WhatsApp, or an installed channel plugin)`.
- The 4 built-in channel `UserSink` impls (`crates/signal/src/user.rs`, `crates/slack/src/user.rs`, `crates/telegram/src/user.rs`, `crates/whatsapp/src/user.rs`) update `fn name(&self) -> &str`.

### 3.2 `plugin.yaml` Schema Additions (Protocol 1, Backwards Compatible)

All additions are optional; existing v1 manifests and `grants.yaml` MACs remain byte-compatible.

1. **`placements[].kind: settings`** (promoted from `RESERVED_KINDS`):
   - Allowed keys: `id`, `kind`, `section`, `icon`, `label`, `status`, `format`, `fallback`.
   - `section`: `"channels"` | `"plugins"` (optional, default `"plugins"`). Only allowed on `kind: settings`.
   - `format`: required (`openui` | `json-render` | `markdown`).
   - Install card line (`GrantKey::Placement`, `Risk::ReadOnly`):
     - `section == Channels`: `"Adds a Settings › Channels tab"`
     - `section == Plugins`: `"Adds a Settings › Plugins panel"`
2. **`capabilities: [channel]`** or **`capabilities: [{ channel: { name?, label?, icon? } }]`**:
   - `name`: optional, defaults to manifest `name`. Must match `^[a-z][a-z0-9-]{0,31}$`. Must NOT be a built-in channel (`slack`, `signal`, `telegram`, `whatsapp`).
   - `label`: optional, defaults to `name`.
   - `icon`: optional lucide icon name, defaults to `"message-square"`.
   - `needs_code_hash`: `true` when `channel` is granted.
   - Install card line (`GrantKey::Channel`, `Risk::Mutating`):
     `"Registers as user channel \`{name}\` (\`message_user via={name}\`)"`
3. **`capabilities: [secrets]`** or **`capabilities: [{ secrets: { prefix? } }]`**:
   - `prefix`: optional, defaults to `format!("plugin.{}.", manifest.name)`.
   - Validation: MUST start with `format!("plugin.{}.", manifest.name)` and contain only `[A-Za-z0-9_.-]` ending with `.`. Any other prefix is a manifest error at `/capabilities/<i>/secrets/prefix`.
   - `needs_code_hash`: `true` when `secrets` is granted.
   - Install card line (`GrantKey::SecretsAccess`, `Risk::Destructive`):
     `"May request, read, store and delete vault secrets under \`{prefix}*\`"`

### 3.3 Pipe Protocol Additions (JSON-RPC 2.0 over stdin/stdout, Protocol 1)

#### Host → Plugin: `channel/deliver` (Request)
Sent by `PluginUserSink::deliver` when `message_user` targets this plugin's channel (timeout: `max(request_timeout_ms, 60_000)` ms):
```json
{
  "jsonrpc": "2.0",
  "id": "p-42",
  "method": "channel/deliver",
  "params": {
    "channel": "imessage",
    "fallback": false,
    "sessions": ["0195..."],
    "origin": "session deadbeef · Build status",
    "text": "Markdown message body",
    "files": [
      { "path": "/abs/path/report.pdf", "name": "report.pdf", "mime": "application/pdf", "bytes": 4096 }
    ]
  }
}
```
Response:
- Bound or fallback delivered: `{"delivered": true, "where": "imessage: mailto:owner@example.com"}`
- Bound pass (`fallback: false`), none of `sessions` bound to this plugin: `{"delivered": false}`
- Delivery failure: `{"delivered": false, "error": "imessage: not signed in"}` (or JSON-RPC error).

#### Plugin → Host: Extended `input` (Request, capability `input`)
```json
{
  "text": "Hello from user",
  "session": "0195...",
  "delivery": "steer",
  "chat": "dm",
  "from": "mailto:alice@example.com",
  "title": null,
  "files": ["/abs/path/inside/plugin-data/<plugin>/inbox/photo.png"]
}
```
- `chat`: `"dm"` (default) | `"group"`.
- `from`: optional sender string; host stamps `ChannelOrigin.from = Some(format!("{plugin}: {from}"))` when non-empty, else `Some(plugin)`.
- `title`: optional group/thread title; host stamps `ChannelOrigin.title`.
- `files`: optional array of absolute paths; host canonicalizes each path and verifies (a) it is a regular file, (b) `size <= agent::MAX_FILE`, and (c) it resides strictly inside `<data_dir>/plugin-data/<plugin>/`. Violations return `-32602`.

#### Plugin → Host: Scoped Vault Secrets (Requests, capability `secrets`)
All four methods check `granted.capabilities.secrets` (else `-32003` not granted) and verify every secret name matches `secrets::vault::valid_name(name)` AND `name.starts_with(&grant.prefix)` (else `-32003` not granted). Secret values are NEVER written to plugin logs, stderr, or wire events.

1. **`secret/request`**:
   - Params: `{ "title": "Sign in to iMessage", "fields": [{ "name": "plugin.imessage.apple_id", "label": "Apple ID", "masked": false, "note": "Apple ID email" }, { "name": "plugin.imessage.password", "label": "Password", "masked": true }], "expires": "5m" }`
   - Host creates/reuses the plugin's headless session (`plugin: <name>`), asks `secrets::SECRETS_ACTOR` with `secrets::Request { session, title, fields, id: None, expires }`.
   - Returns: `{ "status": "stored" | "declined" | "timed_out" | "waived", "stored": [{ "name": "...", "version": 1 }], "expires_ms": 1798051867567 }`.
   - Note: `secret/request` may wait up to `request_timeout_secs` (typically 300s) for human input, so it does NOT count against short control rate limits (it uses a dedicated concurrency slot and `MAX_INFLIGHT`).
2. **`secret/get`**:
   - Params: `{ "name": "plugin.imessage.password" }`
   - Returns: `{ "exists": true, "value": "...", "version": 1 }` or `{ "exists": false }`.
3. **`secret/set`**:
   - Params: `{ "name": "plugin.imessage.state.client", "value": "...", "note": "iMessage session state" }`
   - Calls `secrets::SECRETS_ACTOR` with `secrets::Set { name, value, note, source: format!("plugin:{plugin}") }`.
   - Returns: `{ "name": "...", "version": 1 }`.
4. **`secret/delete`**:
   - Params: `{ "name": "plugin.imessage.password" }`
   - Calls `secrets::SECRETS_ACTOR` with `secrets::Delete { name }`.
   - Returns: `{ "deleted": true }` (or `false` if not found).

### 3.4 Desktop Settings UI (`crates/desktop/ui`)

- **Dynamic route**: `/settings/plugin-<name>` is admitted by `routeTarget` (`isPluginSettingsTab(tab)` matching `^plugin-[a-z][a-z0-9-]{0,31}$`).
- **Tab merging in `SettingsPage.tsx`**:
  - Under `Settings › Channels`, every enabled/runnable plugin with a `kind: 'settings'` placement and `section === 'channels'` appends a dynamic tab `{ id: "plugin-<plugin>", label: placement.label, icon: resolvePluginIcon(placement.icon), scope: 'machine', copyable: false, Component: PluginSettingsTab }`.
  - Under `Settings › Plugins`, plugins with `kind: 'settings'` and `section === 'plugins'` (or omitted) similarly appear as additional tabs beside `Plugins`.
- **`PluginSettingsTab.tsx`**:
  - Renders `<Section title={placement.label}>` with live plugin status dot & tooltip.
  - Subscribes to `useSecretRequests((s) => s.pending)` and filters requests where any field's `name` (or `req.name`) starts with `plugin.${plugin}.`. Renders each pending request directly inline using `<SecretRequestCard />` so the user enters passwords and 2FA codes right in Settings › Channels without leaving the page!
  - Renders `<PluginSurface plugin={plugin} placement={placement.id} session={null} content={content} icon={placement.icon} />` below.
- **`GrantLines.tsx` & `Plugins.tsx`**:
  - Support `GrantKey` values `'channel'` and `'secrets_access'` and `PlacementKind` `'settings'`.

### 3.5 Rust Plugin SDK (`sdk/rust/src/lib.rs`)

Add high-level helpers on `Plugin`:
- `on_channel_deliver<F>(&self, f: F)` wrapping `on_request("channel/deliver", ...)`
- `input_with(&self, params: Value) -> Result<Value, RpcError>`
- `secret_request(&self, title: &str, fields: Value, expires: Option<&str>) -> Result<Value, RpcError>`
- `secret_get(&self, name: &str) -> Result<Option<(String, u32)>, RpcError>`
- `secret_set(&self, name: &str, value: &str, note: Option<&str>) -> Result<u32, RpcError>`
- `secret_delete(&self, name: &str) -> Result<bool, RpcError>`

---

## 4. Group B: External `imessage` Plugin (`/Users/sky/Develop/skymoore/theuth-imessage-plugin`)

### 4.1 Repository Layout & Data Files

- Standalone repo at `/Users/sky/Develop/skymoore/theuth-imessage-plugin` (`git init`, no remote).
- `Cargo.toml` pins:
  ```toml
  imsg = { git = "https://github.com/ehmo/imsg", rev = "2c7ceb08d1b92a948482287bc84cfdd64715e891" }
  ```
- **Vault keys** (encrypted in theuth vault, never plaintext on disk outside runtime `0600` hydration):
  - `plugin.imessage.apple_id` — Apple ID email (unmasked field on Sign-In card, stored in vault).
  - `plugin.imessage.password` — **ephemeral**, requested with `expires: "5m"`, immediately deleted via `secret/delete` after SRP login completes.
  - `plugin.imessage.twofa` — **ephemeral**, requested with `expires: "5m"`, immediately deleted via `secret/delete` after `submit_2fa` completes.
  - `plugin.imessage.state.bundle` — base64 JSON bundle of `imsg`'s sensitive state files (`device.json`, `direct-state.json`, `client.json`, `ids_auth.json`, `push_identity.json`, `ids_cert.der`, `ids_key.der`, `msg_ec.der`, `msg_rsa.der`, `ngm_identity.json`). Restored with mode `0600` into `THEUTH_PLUGIN_DATA/runtime/` on startup and re-synced to the vault after auth/registration/renewal; wiped on Sign out.
- **Non-secret plugin data files** in `THEUTH_PLUGIN_DATA` (`<theuth_data_dir>/plugin-data/imessage/`):
  - `config.json` (`0600`): `{ "owner": "mailto:...", "allowed": ["tel:+1..."], "self_handle": "mailto:...", "baa_signer_cmd": null, "baa_signer_url": null }`
  - `threads.json` (`0600`): `{ "<normalized_handle_or_chat_id>": { "session": "<uuid>", "chat_kind": "dm" | "group", "title": null, "updated_ms": 0 } }`
  - `inbox/`: downloaded inbound MMCS attachments (pruned/kept per file, passed as `input.files`).
  - `runtime/`: ephemeral `0600` directory hydrated from `plugin.imessage.state.bundle` for `imsg::LocalStore` / `Messenger` file APIs.

### 4.2 Sign-In, 2FA & BAA Registration State Machine

```
Unconfigured
  ──[Action: sign_in]──► secret/request (Apple ID + Password, expires=5m)
  ──[SRP login]────────► (if NeedsTwoFactor) AwaitingTwoFactor
                              ──[trigger_2fa + secret/request (6-digit code, expires=5m)]──►
                              ──[submit_2fa + retry login + delete password & 2FA]──►
                         Authenticated (MME + authenticateDS done)
  ──[Action: register]─► Enroll/import push identity + run SEP BAA signer (cmd or URL) + id-register + live id-query verify
  ──[Success]──────────► Connected (APNs courier listening, auto-renew enabled)
  ──[Courier drop]─────► Disconnected (exponential backoff 2s..300s) ──► Connected
  ──[6005/6009 block]──► Blocked (stops retrying; directs user to apple.co/IMFT-mac)
  ──[Action: sign_out]─► Deletes vault keys + wipes runtime/ + clears self_handle ──► Unconfigured
```

### 4.3 Handle Normalization & Access Control

- `normalize_handle(raw: &str) -> Result<String, String>`:
  - Trims whitespace.
  - Accepts `mailto:<email>` (lowercased) or bare email containing `@` → `mailto:<lowercase_email>`.
  - Accepts `tel:<phone>` or bare phone number → strips ` -.()`, prefixes `+` if digits-only, validates `+[0-9]{7,15}` → `tel:+<digits>`.
  - Rejects empty or malformed handles.
- **Authorization**: Only messages from `owner` or a handle in `allowed` are forwarded to `theuth` via `input`. Messages from `self_handle` (when not in self-chat) and message IDs in `SentIds` (512-entry FIFO) are suppressed as self-echoes.
- **Chat commands** (from authorized handles, before sending to agent):
  - `/new` — unbinds the handle's thread so the next message starts a fresh session; replies `"Started a new session."`.
  - `/status` — replies with concise connection/handle/cert status.
  - `/help` — replies with available commands.

### 4.4 Inbound, Reply & `message_user` Paths

1. **Inbound (`ReceivedEvent::Message`)**:
   - Check echo suppression (`SentIds`) and authorization (`owner` or `allowed`).
   - Download any MMCS attachments to `THEUTH_PLUGIN_DATA/inbox/<guid>-<filename>`.
   - Resolve `session` from `threads.json` for the normalized handle / group `chat_id`.
   - Call `plugin().input_with({ text, session, chat, from, title, files })`.
   - Persist returned `session` in `threads.json`.
   - Best-effort `send_typing(true)` while the turn runs.
2. **Reply Path (`agent.events`)**:
   - `TurnStarted { session }`: if `session` is bound, initialize buffer + send typing indicator.
   - `TextDelta { session, text }`: append to session's buffer.
   - `TurnFinished { session }`: take buffer, convert markdown to clean plain text, chunk to ≤ 4,000 chars, send each chunk via `transport.send_text(handle, chunk)` (which uses `send_with_5032_retry`), record sent GUIDs in `SentIds`, clear typing indicator.
   - `Error { session, message }`: if `session` is bound and buffer empty, send `"Error: <message>"`.
   - `secrets.events#SecretRequested` / `tools.approval-requested`: if bound to `session`, post plain-text notice (`"theuth asks for secret <name> — enter it in the desktop app or TUI; it will not be read from this chat."` / `"theuth needs approval for <tool> — approve it in the desktop app or TUI."`).
3. **`message_user via="imessage"` (`channel/deliver`)**:
   - `fallback == false`: search `params.sessions` in order for the first bound handle in `threads.json`; if none, return `{ "delivered": false }`.
   - `fallback == true`: require `owner` configured and transport `Connected`; prefix body with `"{origin}\n{text}"`.
   - Send plain-text chunks, then send each file in `params.files` via `transport.send_file(handle, &file.path, &file.name, &file.mime)`.
   - Return `{ "delivered": true, "where": format!("imessage: {handle}") }`.

### 4.5 Tools Exposed to the Model

| Tool | Risk (`readOnlyHint`) | Purpose |
| --- | --- | --- |
| `imessage_status` | `read_only` (`true`) | Auth/connection state, self handle, Apple ID (masked), IDS cert days left, owner, allowed handles, bound threads, sent/received counts. |
| `imessage_owner_set` | `mutating` (`false`) | Set or update owner handle (`mailto:` or `tel:`). |
| `imessage_allow` | `mutating` (`false`) | Add a handle to the allowlist. |
| `imessage_remove_allowed` | `mutating` (`false`) | Remove a handle from the allowlist. |

---

## 5. Platform Behaviour

- **macOS (Apple Silicon / Intel)**: Full support for both Group A (theuth) and Group B (`imessage` plugin). BAA signing works via a spare jailbroken iOS dongle (`scripts/baa-signer/build-ios.sh`), a dedicated SIP-disabled Mac (`scripts/baa-signer/build-macos.sh`), or a temporary 5-minute SIP toggle every ~90 days.
- **Linux**: Full support for Group A and daily Group B messaging once `ids_cert.der` is minted (remote BAA signer URL supported via `baa_signer_url`).
- **Windows**: External plugins are disabled in v1 per design 216 §9.5 (`cfg!(windows)` guard in `PluginsPlugin::start`).
- **iOS / Web clients**: Render Settings › Channels › iMessage via the standard `plugin_surface` + `SecretRequestCard` RPC/events over the existing mesh/link transport — no iOS native code changes required.

---

## 6. Out of Scope (v1)

- Carrier SMS / RCS fallback (`imsg` is iMessage-only).
- Scraping or modifying `Messages.app` / `chat.db` / `identityservicesd`.
- CloudKit Messages-in-iCloud historical backfill (`imsg read` / `poll`) and iCloud Photos.
- Phone-number (`tel:`) SIM silent-SMS registration (users send/receive to `tel:` handles; registering the plugin's *own* handle uses `mailto:` Apple ID email or an already-confirmed handle on the account).
- Outbound tapbacks, message effects, link-preview balloons, and group admin mutations (`group-rename`, `group-participants`).
- Voice-note STT / TTS briefing flows inside the plugin.

---

## 7. Lane Plan Summary

### Group A (`theuth` repo — integrated by `omp` Opus)

| Lane | Brief | Owned Files | Estimate |
| --- | --- | --- | --- |
| **A1** | `docs/tasks/imsg/L1-manifest-grants-sdk.md` | `crates/plugins/src/manifest.rs`, `crates/plugins/src/grants.rs`, `sdk/manifest.schema.json`, `sdk/rust/src/lib.rs` | M (~450 LOC + tests) |
| **A2** | `docs/tasks/imsg/L2-channel-sink-and-secrets-broker.md` | `crates/plugins/src/channel_sink.rs`, `crates/plugins/src/psecrets.rs`, `crates/plugins/src/broker.rs`, `crates/plugins/src/actor.rs` | L (~700 LOC + tests) |
| **A3** | `docs/tasks/imsg/L3-settings-panel-ui.md` | `crates/desktop/ui/src/components/settings/PluginSettingsTab.tsx`, `PluginSettingsTab.test.tsx`, `route-target.ts`, `SettingsPage.tsx`, `Plugins.tsx`, `crates/desktop/ui/src/components/plugins/GrantLines.tsx` | M (~400 LOC + tests) |

### Group B (`/Users/sky/Develop/skymoore/theuth-imessage-plugin` — written & integrated ONLY by `agy` Gemini)

| Lane | Brief | Owned Files | Estimate |
| --- | --- | --- | --- |
| **B1** | `docs/tasks/L1-state-auth-and-transport.md` | `src/state.rs`, `src/auth.rs`, `src/imsg_transport.rs`, `src/mock_transport.rs` | L (~850 LOC + tests) |
| **B2** | `docs/tasks/L2-channel-router-and-tools.md` | `src/channel.rs` | M (~550 LOC + tests) |
| **B3** | `docs/tasks/L3-settings-ui-and-main.md` | `src/settings_ui.rs`, `src/main.rs` | M (~450 LOC + tests) |
