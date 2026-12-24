# Lane A2: Channel Sink, Scoped Secrets Broker & Extended Input (Design 257)

## Goal

Implement the host-side runtime wiring in `crates/plugins` that makes any external channel plugin work end-to-end:
1. `crates/plugins/src/channel_sink.rs`: `PluginUserSink` implementing `agent::UserSink`, bridging `message_user` (`UserChannels`) to the plugin's `channel/deliver` JSON-RPC request, plus `register`/`unregister` lifecycle helpers.
2. `crates/plugins/src/psecrets.rs`: Host-brokered `secret/request`, `secret/get`, `secret/set`, and `secret/delete` strictly scoped to the plugin's granted `secrets.prefix` (`plugin.<name>.`).
3. `crates/plugins/src/broker.rs`: Extend `broker::input` to accept optional `files` (strictly confined to `<data_dir>/plugin-data/<plugin>/` and ≤ `agent::MAX_FILE`), `chat` (`dm` | `group`), `from`, and `title`; make `headless` `pub(crate)` so `psecrets` shares the plugin's headless session.
4. `crates/plugins/src/actor.rs`: Wire `channel_sink` registration/unregistration into plugin start/stop/end/uninstall, check duplicate channel names across plugins on load/check, expose `channel` and `secrets` in `grants_view`, and dispatch `secret/request|get|set|delete` in `on_request`.

**LICENCE-NEUTRALITY RULE:** This is generic theuth infrastructure. Do NOT name `imsg` or iMessage anywhere in code, comments, error messages, or tests.

**NO-COMPILE RULE:** Do NOT run `cargo build`, `cargo check`, `cargo test`, or `npm`/`bun`. Write clean, warning-free Rust code and unit tests only; the integrator compiles everything later.

---

## Owned Files (create or edit ONLY these)

- `crates/plugins/src/channel_sink.rs`
- `crates/plugins/src/psecrets.rs`
- `crates/plugins/src/broker.rs`
- `crates/plugins/src/actor.rs`

Do NOT edit `lib.rs`, `types.rs`, `manifest.rs`, or `grants.rs` — those are frozen or owned by Lane A1.

## Files You May Read

- `docs/design/257-imsg-plan.md` (§3.1, §3.3)
- `crates/plugins/src/types.rs`
- `crates/plugins/src/host.rs` (`Conn::request`, `Conn::request_with`, `PipeError`)
- `crates/plugins/src/ptools.rs` (`Line` pattern)
- `crates/agent/src/user.rs` (`UserSink`, `UserChannels`, `USER_ACTOR`, `RegisterUserSink`, `UnregisterUserSink`, `Outbound`, `MAX_FILE`)
- `crates/agent/src/communication.rs` (`ChannelOrigin`, `ChannelVia`, `ChannelChat`)
- `crates/secrets/src/lib.rs` (`SECRETS_ACTOR`, `Request`, `Set`, `Delete`, `Outcome`, `SecretRequestField`, `handle`)
- `crates/secrets/src/vault.rs` (`valid_name`, `get_versioned`)
- `crates/secrets/src/expiry.rs` (`normalize`)

---

## Frozen Contract & Exact Literal Strings

### Exact Error & Status Strings (DO NOT DRIFT)
1. `channel_sink.rs`:
   - Plugin down/restarting on `deliver`: `format!("{}: plugin {} is not running", self.channel, self.plugin)`
   - Timeout on `deliver`: `format!("{}: delivery timed out", self.channel)`
   - Malformed response JSON: `format!("{}: invalid channel/deliver response: {e}", self.channel)`
   - `delivered == true` with `destination: None`: default `Ok(Some(self.channel.clone()))`
   - `delivered == false` with `error: Some(e)`: `Err(e)`
   - `delivered == false` with `error: None`: `Ok(None)`
2. `psecrets.rs`:
   - Invalid vault secret name: `PipeError::params("/name", "name must match [A-Za-z0-9_.-]{1,64}")`
   - Secret outside granted prefix: `PipeError::not_granted("secret", name)` (code `-32003`)
   - Empty or >16 fields in `secret/request`: `PipeError::params("/fields", "fields must have 1 to 16 entries")`
   - Empty `title` in `secret/request`: `PipeError::params("/title", "`title` is required")`
   - Missing secrets actor/vault: `PipeError { code: -32000, message: "the secrets vault is not available".into(), data: None }`
   - `PluginSecretRequestResult.status` exact values: `"stored"`, `"waived"`, `"timed_out"`, `"declined"`.
   - `secrets::Set.source`: `format!("plugin:{plugin}")`.
3. `broker.rs` (`input`):
   - `chat` validation: `"dm"` → `agent::ChannelChat::Dm`, `"group"` → `agent::ChannelChat::Group`, anything else → `PipeError::params("/chat", "expected dm or group")`.
   - `from`: when `Some(s)` and `!s.trim().is_empty()`, set `ChannelOrigin.from = Some(format!("{plugin}: {}", s.trim()))`; else `Some(plugin)`.
   - `files`: each item must be an absolute path string; canonicalize both `plugin_data_dir` and the file path; verify (a) file exists & is a regular file, (b) `metadata.len() <= agent::MAX_FILE`, (c) canonical file path `starts_with(&canonical_data_dir)`. On containment failure return `PipeError::params("/files", "file must reside inside the plugin's data directory")`.
4. `actor.rs`:
   - Duplicate channel name across two plugins (`channel_clashes`):
     - `path`: `"/capabilities"`
     - `message`: `format!("channel `{channel}` is already provided by plugin `{other}`")`

---

## Step-by-Step Work

### 1. Implement `crates/plugins/src/channel_sink.rs`
Fill in all `todo!()` bodies keeping the exact frozen struct/method signatures:
- `PluginUserSink::new(channel, plugin, line, request_timeout_ms)`:
  - `timeout = Duration::from_millis(request_timeout_ms).max(CHANNEL_DELIVER_TIMEOUT)`
- `PluginUserSink::build_params(&self, m: &Outbound, fallback: bool) -> ChannelDeliverParams`:
  - Map `m.sessions` via `.to_string()`, `m.files` to `ChannelDeliverFile { path: f.path.display().to_string(), name, mime, bytes }`.
- `PluginUserSink::map_result(channel: &str, res: ChannelDeliverResult) -> Result<Option<String>, String>`:
  - If `res.delivered`: `Ok(Some(res.destination.filter(|d| !d.trim().is_empty()).unwrap_or_else(|| channel.to_owned())))`.
  - Else if `let Some(err) = res.error`: `Err(err)`.
  - Else: `Ok(None)`.
- `UserSink::deliver`:
  - Read `conn = self.line.read().ok().and_then(|l| l.clone())`. If `None`, return `Err(format!("{}: plugin {} is not running", self.channel, self.plugin))`.
  - Build `params = serde_json::to_value(self.build_params(m, fallback))...`.
  - Call `tokio::time::timeout(self.timeout, conn.request(METHOD_CHANNEL_DELIVER, params)).await`.
    - Wait: note `Conn::request` uses `conn`'s own internal timeout (`request_timeout_ms`). Check `host.rs` `Conn::request_with` — if `Conn` enforces its own timeout, check how `Conn` works and either use `conn.request(METHOD_CHANNEL_DELIVER, params)` or add a small helper if needed (remember `host.rs` is NOT owned by A2! Check `host.rs` before writing: `Conn::request_with` takes `cancel: Option<CancellationToken>`; `Conn::request` uses `self.timeout`. So call `conn.request(METHOD_CHANNEL_DELIVER, params)` — wait: if `Conn` has `self.timeout`, check `host.rs` lines 140-195 to be sure! Do not edit `host.rs`).
  - Deserialize `ChannelDeliverResult`, call `Self::map_result(&self.channel, parsed)`.
- `register(rt, sink)`:
  - `let Some(users) = rt.lookup_when::<agent::UserChannels>(agent::USER_ACTOR).await else { return };`
  - `let _ = users.ask(agent::RegisterUserSink(sink)).await;`
- `unregister(channel)`:
  - `if let Ok(Some(users)) = kameo::actor::ActorRef::<agent::UserChannels>::lookup(agent::USER_ACTOR) { let _ = users.ask(agent::UnregisterUserSink(channel)).await; }`

### 2. Implement `crates/plugins/src/psecrets.rs`
Fill in all `todo!()` bodies keeping the exact frozen signatures:
- `check_name(name, grant)`:
  - Check `secrets::vault::valid_name(name)` → else `PipeError::params("/name", "name must match [A-Za-z0-9_.-]{1,64}")`.
  - Check `name.starts_with(&grant.prefix)` → else `PipeError::not_granted("secret", name)`.
- `request(slot, plugin, grant, params)`:
  - Deserialize `PluginSecretRequestParams` (errors → `PipeError::params("/", e.to_string())`).
  - Validate `!p.title.trim().is_empty()`, `1..=16` fields, unique field names, and `check_name(&f.name, &grant)` for every field.
  - Normalize optional `expires` via `secrets::expiry::normalize(&e, crate::actor::now_ms())` (error → `PipeError::params("/expires", e)`).
  - Obtain headless session via `crate::broker::headless(&slot, &plugin, tools::Risk::ReadOnly).await?`.
  - Look up `kameo::actor::ActorRef::<secrets::SecretsActor>::lookup(secrets::SECRETS_ACTOR)` → if missing, return vault-unavailable `PipeError`.
  - Build `secrets::Request { session, title: Some(p.title), fields, id: None, expires }` where each `SecretRequestField` has `current: None`.
  - Ask `actor.ask(req).await` (handle `SendError` → `PipeError` with code `-32000`).
  - Map `Outcome` to `PluginSecretRequestResult`:
    - `status`: if `!out.stored.is_empty()` → `"stored"`, else if `out.waived` → `"waived"`, else if `out.timed_out` → `"timed_out"`, else `"declined"`.
    - `stored`: `out.stored.into_iter().map(|(name, version)| PluginSecretStored { name, version }).collect()`.
    - `expires_ms`: `out.expires_ms`.
- `get(rt, grant, params)`:
  - Deserialize `PluginSecretGetParams`, call `check_name(&p.name, &grant)?`.
  - Call `secrets::handle(&rt).await` → if `None`, return vault-unavailable `PipeError`.
  - Call `vault.get_versioned(&p.name)`:
    - `Some((version, val))` → `PluginSecretGetResult { exists: true, value: Some((*val).clone()), version: Some(version) }`
    - `None` → `PluginSecretGetResult { exists: false, value: None, version: None }`
  - NEVER log `val`.
- `set(plugin, grant, params)`:
  - Deserialize `PluginSecretSetParams`, call `check_name(&p.name, &grant)?`.
  - Look up `SECRETS_ACTOR`, ask `secrets::Set { name: p.name, value: p.value, note: p.note, source: format!("plugin:{plugin}") }`.
  - Return `PluginSecretSetResult { name: info.name, version: info.current }`.
- `delete(grant, params)`:
  - Deserialize `PluginSecretDeleteParams`, call `check_name(&p.name, &grant)?`.
  - Look up `SECRETS_ACTOR`, ask `secrets::Delete { name: p.name }`.
  - Map `Ok(())` → `{ deleted: true }`, `Err(msg)` containing `"unknown"` / `"not found"` → `{ deleted: false }`, other `Err` → `PipeError` `-32000`.

### 3. Update `crates/plugins/src/broker.rs`
- Change `async fn headless(...)` to `pub(crate) async fn headless(...)`.
- Update `pub(crate) async fn input(plugin: String, data_dir: std::path::PathBuf, params: Value) -> Result<Value, PipeError>`:
  - Parse optional `chat` (`"dm"` | `"group"`, default `Dm`).
  - Parse optional `from` (`String`), formatting `ChannelOrigin.from` per Frozen Contract.
  - Parse optional `title` (`String`).
  - Parse optional `files` (`Vec<String>`): validate via a pure helper `pub(crate) fn validate_input_files(data_dir: &Path, raw: &[String]) -> Result<Vec<PathBuf>, PipeError>` enforcing absolute path, canonicalized containment under `canonicalize(data_dir)`, regular file, and `len <= agent::MAX_FILE`.
  - Pass `files`, `chat`, `from`, `title` into `agent::SendInput`.

### 4. Update `crates/plugins/src/actor.rs`
1. Track `channel: Option<String>` on `Entry` (initialized to `None` in `new_entry`).
2. Add `fn channel_clashes(&self, name: &str, m: &Manifest) -> Vec<CheckIssue>`:
   - If `let Some(ch) = &m.capabilities.channel`: check all other `self.plugins` entries whose parsed manifest declares `capabilities.channel` with the same `ch.name`. If found, return `CheckIssue { path: "/capabilities".into(), message: format!("channel `{}` is already provided by plugin `{}`", ch.name, other) }`.
   - Call `channel_clashes` in `reload` and `CheckPath`.
3. Channel sink lifecycle:
   - Add `fn register_channel(&mut self, name: &str, req: &Grants)`:
     - Unregister any prior channel if it changed (`e.channel.take()`).
     - If `let Some(ch) = &req.capabilities.channel`: store `e.channel = Some(ch.name.clone())`, construct `Arc::new(crate::channel_sink::PluginUserSink::new(ch.name.clone(), name.to_owned(), e.line.clone(), self.cfg.request_timeout_ms))`, spawn `crate::channel_sink::register(self.rt.clone(), sink)`.
   - Add `fn unregister_channel(&mut self, name: &str)`:
     - If `let Some(ch) = self.plugins.get_mut(name).and_then(|e| e.channel.take())`: spawn `crate::channel_sink::unregister(ch)`.
   - Call `self.register_channel(name, &req)` in `start()` and `apply_live()`.
   - Call `self.unregister_channel(name)` in `SetEnabled { on: false }`, `Uninstall`, `FolderChanged` (removed folder), `ShutdownAll`, and `ProcessEnded` when `stopping` is `Some(AfterStop::Disable | AfterStop::Gone)` or `Next::Failed | Next::Exited` (keep sink registered across brief `Backoff`/`Again` restarts just like `ptools`!).
4. Update `grants_view(g: &Grants)`:
   - Include `"channel": g.capabilities.channel` and `"secrets": g.capabilities.secrets` under `"capabilities"`.
5. Update `on_request`:
   - Pass `self.paths.data.join(name)` to `broker::input(plugin, data_dir, params)`.
   - Add match arms for `crate::psecrets::METHOD_SECRET_REQUEST`, `METHOD_SECRET_GET`, `METHOD_SECRET_SET`, `METHOD_SECRET_DELETE`:
     - Check `granted.capabilities.secrets.clone()` (else log and reply `PipeError::not_granted("capability", "secrets")`).
     - Increment `inflight`, spawn task calling the corresponding `psecrets::*` function, decrement `inflight`, reply via `conn.reply(id, r)`.
     - Do NOT log `params` or `r` for `secret/get` or `secret/set`!

---

## Tests You Must Write

1. **`crates/plugins/src/channel_sink.rs` tests**:
   - `build_params_maps_outbound_and_files`
   - `map_result_handles_delivered_unmatched_and_error`
   - `deliver_returns_not_running_when_line_is_empty`
   - `register_and_unregister_with_user_channels`: spawns `agent::UserChannels`, registers a `PluginUserSink`, verifies `Deliver { via: Some("demo"), .. }` reaches the sink, then unregisters and verifies `"no user channel named demo"`.
2. **`crates/plugins/src/psecrets.rs` tests**:
   - `check_name_enforces_prefix_and_vault_syntax`: accepts `"plugin.demo.token"`, rejects `"plugin.other.token"`, `"openai.api_key"`, `"plugin.demo.bad/slash"`, `"plugin.demo."` (Wait: check `secrets::vault::valid_name` rules!).
   - `get_set_delete_round_trip_in_temp_vault`: opens a temp `secrets::Vault` with `KeyStore::File` (same pattern as `grants.rs` tests), verifies `set` → `get` returns value+version → `delete` returns `true` → `get` returns `exists: false` → `delete` again returns `false`.
   - `request_rejects_out_of_prefix_field_before_touching_actor`: verifies a `secret/request` with a field outside `grant.prefix` fails with `-32003`.
3. **`crates/plugins/src/broker.rs` tests**:
   - `validate_input_files_enforces_data_dir_containment`: accepts a regular file inside `data_dir/inbox/`, rejects relative paths, rejects paths outside `data_dir` (including `../` traversal), rejects directories, and rejects non-existent files.
4. **`crates/plugins/src/actor.rs` tests**:
   - `grants_view_includes_channel_and_secrets`
   - `channel_clashes_detects_duplicate_channel_name`

---

## Acceptance Criteria

- Only owned files were modified.
- Zero mentions of `imsg` or iMessage anywhere.
- Secret values are never logged in `actor.rs` or `psecrets.rs`.
- Every `todo!()` in `channel_sink.rs` and `psecrets.rs` is replaced with clean production code.
- All unit tests listed above are written.
