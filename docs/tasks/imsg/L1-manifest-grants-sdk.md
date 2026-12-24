# Lane A1: Manifest, Grants, JSON Schema & Rust Plugin SDK (Design 257)

## Goal

Extend theuth's external plugin manifest parser, grant verifier, JSON Schema, and Rust plugin SDK (`sdk/rust`) with the generic, licence-neutral primitives any external channel plugin needs:
1. Promote `placements[].kind: settings` with optional `section: channels | plugins`.
2. Add `capabilities: [channel]` / `channel: { name?, label?, icon? }` (with built-in channel collision rejection).
3. Add `capabilities: [secrets]` / `secrets: { prefix? }` (strictly namespace-locked to `plugin.<name>.`).
4. Emit exact frozen install-card lines and enforce `covers()` widening + `needs_code_hash()` checks.
5. Add ergonomic Rust SDK helpers (`on_channel_deliver`, `input_with`, `secret_request`, `secret_get`, `secret_set`, `secret_delete`).

**LICENCE-NEUTRALITY RULE:** This is generic theuth infrastructure. Do NOT name `imsg` or iMessage anywhere in code, comments, error messages, or tests. Use neutral names like `demo-chat`, `bridge`, or `echo-channel` in tests.

**NO-COMPILE RULE:** Do NOT run `cargo build`, `cargo check`, `cargo test`, or `npm`/`bun`. Write clean, warning-free Rust and JSON code and unit tests only; the integrator compiles everything later.

---

## Owned Files (create or edit ONLY these)

- `crates/plugins/src/manifest.rs`
- `crates/plugins/src/grants.rs`
- `sdk/manifest.schema.json`
- `sdk/rust/src/lib.rs`

Do NOT edit any other file. Shared types in `crates/plugins/src/types.rs` and `crates/plugins/src/lib.rs` are already frozen.

## Files You May Read

- `docs/design/257-imsg-plan.md` (§2, §3.2, §3.3, §3.5)
- `crates/plugins/src/types.rs`
- `crates/plugins/src/channel_sink.rs` (`BUILTIN_CHANNELS`)
- `crates/plugins/src/psecrets.rs` (`METHOD_SECRET_*`)
- `crates/plugins/src/manifest.rs`
- `crates/plugins/src/grants.rs`
- `sdk/manifest.schema.json`
- `sdk/rust/src/lib.rs`

---

## Frozen Contract & Exact Literal Strings

### Shared Types Already Defined in `crates/plugins/src/types.rs`
- `PlacementKind::Settings`
- `SettingsSection::{Channels, Plugins}` (default `Plugins`)
- `PlacementInfo.section: Option<SettingsSection>`
- `GrantKey::{Channel, SecretsAccess}`
- `Capabilities { notify: bool, input: bool, call: Option<CallGrant>, channel: Option<ChannelGrant>, secrets: Option<SecretsGrant> }`
- `ChannelGrant { name: String, label: String, icon: String }`
- `SecretsGrant { prefix: String }`

### Built-in Reserved Channel Names (`crate::channel_sink::BUILTIN_CHANNELS`)
`["slack", "signal", "telegram", "whatsapp"]`

### Exact Literal Strings (DO NOT DRIFT)
1. Unknown placement kind error:
   `"unknown placement kind `{other}` (sidebar | status | tile | command | settings)"`
2. Unknown capability error:
   `"unknown capability `{other}` (notify | input | call | channel | secrets)"`
3. Invalid `section` placement key on non-settings placement:
   `"section applies to settings placements only"`
4. Built-in channel collision error (at `/capabilities/<i>/channel/name` or `/capabilities/<i>`):
   `"channel name `{name}` is reserved for a built-in channel"`
5. Bad channel name syntax error:
   `"channel name `{name}` must match ^[a-z][a-z0-9-]{{0,31}}$"`
6. Bad secrets prefix error (must start with `format!("plugin.{plugin}.")`, end with `.`, and match `[A-Za-z0-9_.-]+`):
   `"secrets prefix `{prefix}` must start with `plugin.{plugin}.`, end with `.`, and use only [A-Za-z0-9_.-]"`
7. Install-card lines (`manifest::card_lines`):
   - `PlacementKind::Settings` with `section == Some(SettingsSection::Channels)`:
     `"Adds a Settings › Channels tab"` (`GrantKey::Placement`, `Risk::ReadOnly`)
   - `PlacementKind::Settings` with `section != Some(SettingsSection::Channels)`:
     `"Adds a Settings › Plugins panel"` (`GrantKey::Placement`, `Risk::ReadOnly`)
   - `Capabilities.channel = Some(ch)`:
     `"Registers as user channel `{}` (`message_user via={}`)"` (`GrantKey::Channel`, `Risk::Mutating`)
   - `Capabilities.secrets = Some(sec)`:
     `"May request, read, store and delete vault secrets under `{}*`"` (`GrantKey::SecretsAccess`, `Risk::Destructive`)

---

## Step-by-Step Work

### 1. `crates/plugins/src/manifest.rs`
1. Remove `"settings"` from `RESERVED_KINDS` (keep `["header", "composer", "card", "tray", "view"]`).
2. In `placement_decls`:
   - Map `"settings" => PlacementKind::Settings`.
   - Update unknown placement kind error message to include `settings`.
   - For `PlacementKind::Settings`:
     - `has_format = true`
     - `known = &["id", "kind", "section", "icon", "label", "status", "format", "fallback"]`
     - In the unknown-keys loop, if `k == "section"` on a non-`Settings` placement, emit error `"section applies to settings placements only"`.
     - Format is required (`needed = kind == PlacementKind::Tile || kind == PlacementKind::Settings || open == Some(OpenMode::Popover)`).
     - Parse optional `section`: `one_of(&ptr(&base, "section"), val, &[("channels", SettingsSection::Channels), ("plugins", SettingsSection::Plugins)]).unwrap_or(SettingsSection::Plugins)`. Set `section: Some(sec)` for `PlacementKind::Settings`, `None` for other kinds.
   - Update `placement_text`:
     - `PlacementKind::Settings if p.section == Some(SettingsSection::Channels) => "Adds a Settings › Channels tab".to_owned()`
     - `PlacementKind::Settings => "Adds a Settings › Plugins panel".to_owned()`
3. In `capability_list`:
   - Pass `plugin: &str` into `capability_list(v: &mut V, val: &Value, plugin: &str) -> Capabilities`.
   - Update the malformed-item error to: `"expected `notify`, `input`, `call: {tools, max_risk}`, `channel` or `secrets`"`.
   - Support shorthand string `"channel"` → `ChannelGrant { name: plugin.to_owned(), label: plugin.to_owned(), icon: "message-square".to_owned() }` (still validate `name` against `BUILTIN_CHANNELS`!).
   - Support mapping `channel: { name?, label?, icon? }`:
     - Warn on unknown keys outside `["name", "label", "icon"]`.
     - `name` defaults to `plugin.to_owned()`. Validate `name_syntax(&name)` and reject if `crate::channel_sink::BUILTIN_CHANNELS.contains(&name.as_str())`.
     - `label` defaults to `name.clone()`.
     - `icon` defaults to `"message-square".to_owned()`.
   - Support shorthand string `"secrets"` → `SecretsGrant { prefix: format!("plugin.{plugin}.") }`.
   - Support mapping `secrets: { prefix? }`:
     - Warn on unknown keys outside `["prefix"]`.
     - `prefix` defaults to `format!("plugin.{plugin}.")`.
     - Validate `prefix.starts_with(&format!("plugin.{plugin}.")) && prefix.ends_with('.') && prefix.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))`.
   - Update unknown capability error to the frozen literal string above.
4. In `needs_code_hash(g: &Grants) -> bool`:
   - Also return `true` when `g.capabilities.channel.is_some() || g.capabilities.secrets.is_some()`.
5. In `card_lines(...)`:
   - Emit `GrantKey::Channel` line when `req.capabilities.channel` is `Some(ch)` and (`prior` is `None` or `prior.capabilities.channel.as_ref() != Some(ch)`).
   - Emit `GrantKey::SecretsAccess` line when `req.capabilities.secrets` is `Some(sec)` and (`prior` is `None` or `prior.capabilities.secrets.as_ref() != Some(sec)`).

### 2. `crates/plugins/src/grants.rs`
1. In `covers(granted: &Grants, requested: &Grants) -> bool`:
   - `channel`:
     - `(None, _) => true`
     - `(Some(_), None) => false`
     - `(Some(r), Some(g)) => r.name == g.name` (note: changing `label`/`icon` is cosmetic, changing `name` is widening; or require `r == g` — require `r == g` so any channel identity change re-prompts cleanly).
   - `secrets`:
     - `(None, _) => true`
     - `(Some(_), None) => false`
     - `(Some(r), Some(g)) => r.prefix.starts_with(&g.prefix)` (a narrower sub-prefix like `plugin.foo.auth.` is covered by `plugin.foo.`; a wider or sibling prefix is NOT covered).
   - Include `&& channel && secrets` in `covers`'s return expression.

### 3. `sdk/manifest.schema.json`
1. Update `placements.items.properties`:
   - Update `kind.description` to note `settings` is supported in v1+ (`sidebar | status | tile | command | settings`).
   - Add `"section": { "enum": ["channels", "plugins"], "default": "plugins", "description": "settings placement only: which Settings category hosts this tab." }`.
2. Update `capabilities.items.oneOf`:
   - Add `"channel"` and `"secrets"` to string enum `["notify", "input", "channel", "secrets"]`.
   - Add object schema for `channel: { name?, label?, icon? }`.
   - Add object schema for `secrets: { prefix? }`.

### 4. `sdk/rust/src/lib.rs`
Add these public methods on `Plugin` (keeping the SDK dependency-free aside from `serde_json` + `std`):
1. `pub fn on_channel_deliver<R: IntoReply>(&self, f: impl Fn(Value) -> R + Send + Sync + 'static)`
   - Delegates to `self.on_request("channel/deliver", f)`.
2. `pub fn input_with(&self, params: Value) -> Result<Value, RpcError>`
   - Delegates to `self.request("input", params)`.
3. `pub fn secret_request(&self, title: &str, fields: Value, expires: Option<&str>) -> Result<Value, RpcError>`
   - Builds `{"title": title, "fields": fields}` (plus `"expires": e` if `Some(e)`) and calls `self.request("secret/request", p)`.
4. `pub fn secret_get(&self, name: &str) -> Result<Option<(String, u32)>, RpcError>`
   - Calls `self.request("secret/get", json!({"name": name}))`. If `result["exists"] == true`, extracts `(value_str, version_u32 as u32)` → `Ok(Some((v, ver)))`; else `Ok(None)`.
5. `pub fn secret_set(&self, name: &str, value: &str, note: Option<&str>) -> Result<u32, RpcError>`
   - Builds `{"name": name, "value": value}` (plus `"note": n` if `Some(n)`), calls `self.request("secret/set", p)`, returns `result["version"].as_u64().unwrap_or(1) as u32`.
6. `pub fn secret_delete(&self, name: &str) -> Result<bool, RpcError>`
   - Calls `self.request("secret/delete", json!({"name": name}))`, returns `result["deleted"].as_bool().unwrap_or(false)`.

---

## Tests You Must Write

1. **`crates/plugins/src/manifest.rs` tests**:
   - `settings_placement_parses_channels_and_plugins_sections`: parses `kind: settings` with `section: channels` and omitted `section` (defaults to `Plugins`), verifies `card_lines` produces exact frozen strings, and verifies `section` on `kind: sidebar` produces an error.
   - `channel_and_secrets_capabilities_validate_and_render_cards`: tests both shorthand (`[channel, secrets]`) and object forms, verifies `needs_code_hash` is `true`, verifies exact frozen `GrantKey::Channel` and `GrantKey::SecretsAccess` card lines, verifies widening detection when `channel` or `secrets` is added to an existing grant.
   - `channel_rejects_builtin_names_and_secrets_rejects_escape_prefix`: tests `channel: { name: signal }` / `slack` / `telegram` / `whatsapp` are errors, and `secrets: { prefix: "openai." }` / `plugin.other.` / `plugin.demo` (no trailing dot) are errors.
2. **`crates/plugins/src/grants.rs` tests**:
   - `covers_checks_channel_and_secrets`: verifies adding `channel` or `secrets` fails `covers`, changing channel name fails `covers`, narrowing `secrets.prefix` (`plugin.turns.auth.` under `plugin.turns.`) passes `covers`, widening or sibling prefix fails `covers`, and existing `grants.yaml` without `channel`/`secrets` still deserializes and verifies HMAC identically.
3. **`sdk/rust/src/lib.rs` tests**:
   - `channel_and_secrets_sdk_helpers_round_trip`: uses `Plugin::new()` + `drive()` with a mock `Responder` to test `on_channel_deliver`, `input_with`, `secret_request`, `secret_get` (both `exists: true` and `exists: false`), `secret_set`, and `secret_delete`.

---

## Acceptance Criteria

- Only owned files were modified.
- Zero mentions of `imsg` or iMessage anywhere.
- Every literal string matches the Frozen Contract verbatim.
- All existing tests in `manifest.rs`, `grants.rs`, and `sdk/rust/src/lib.rs` remain intact and valid.
- All new tests listed above are present and thorough.
