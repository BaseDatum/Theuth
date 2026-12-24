# Lane L3: `crates/agent` Supervisor Integration, Subscription Refresh Fix, Live Broadcast & TUI Live Picker

**Feature:** Live Model Catalog (T-875, design doc `docs/design/255-modelcat-plan.md`)  
**Worker rules:** Do NOT ask questions. Do NOT run `cargo build`, `cargo check`, `cargo test`, or `npm`/`bun`. Edit ONLY your owned files.

---

## 1. Goal

Wire the live model catalog into `Agents` and TUI:

1. Implement `Agents` live-catalog methods in `crates/agent/src/supervisor/core/catalog_live.rs` (`model_catalog_status`, `effective_catalog_url`, `finish_live_catalog_refresh`, `refresh_login_provider_from_catalog`, `reload_catalog_from_disk`).
2. Update `crates/agent/src/supervisor/core/providers.rs`:
   - In `reload_catalog`: increment `self.catalog_generation`, and publish `AgentEvent::ModelCatalogChanged { generation, source, fetched_at_ms }` so every connected client's model picker updates live without a restart.
   - In `listed_providers`: accept `Catalog::is_bundled(&p.id) || models::ROUTABLE.contains(&p.id.as_str()) || custom.contains(&p.id)`.
   - In `refresh_provider_models`: fix the `(_, None)` login-kind branch (subscription OAuth login with no API key, e.g. Anthropic, xAI) so it calls `self.refresh_login_provider_from_catalog(name).await` instead of `self.reset_provider_models(Some(name)).await` — **never** wiping user `models.json` entries!
   - Keep `reset_provider_models` working as the explicit user opt-in reset.
   - Mark `self.catalog_refresh.mark_self_write()` when `write_models` / `remove_models` writes user `models.json` from inside `Agents` so the disk watcher does not double-reload (wait: only `models.dev.json` is suppressed in L2's watcher, or marking self-write is safe; reloading once is fine too — calling `self.catalog_refresh.mark_self_write()` is optional and safe).
3. Update `crates/agent/src/supervisor/tests/providers.rs` lines ~637-642 where the old test asserted no-key refresh called `reset_provider_models`.
4. Write supervisor integration tests in `crates/agent/src/supervisor/tests/catalog_live.rs`.
5. Update `crates/tui/src/components/models.rs` so the TUI model picker subscribes to `AgentEvent::ModelCatalogChanged` and re-fetches `Request::ListModels` live when open.

---

## 2. File Ownership

### OWNED files (edit ONLY these)
- `crates/agent/src/supervisor/core/catalog_live.rs`
- `crates/agent/src/supervisor/core/providers.rs`
- `crates/agent/src/supervisor/tests/catalog_live.rs`
- `crates/agent/src/supervisor/tests/providers.rs`
- `crates/tui/src/components/models.rs`

### READ-ONLY files (read for context; DO NOT edit)
- `docs/design/255-modelcat-plan.md`
- `crates/models/src/catalog_live.rs`
- `crates/agent/src/catalog_refresh.rs`
- `crates/agent/src/lib.rs` (frozen `AgentEvent::ModelCatalogChanged`, `ModelCatalogStatus`, `ModelCatalogRefreshResult`, `ModelCatalogConfig`)
- `crates/agent/src/supervisor.rs` (already has `catalog_generation`, `catalog_refresh`, `catalog_url_override` on `Agents`)
- `crates/agent/src/supervisor/providers.rs` (already routes `GetModelCatalogStatus`, `RefreshModelCatalog`, `FinishModelCatalogRefresh`, `ReloadCatalogFromDisk`, `ApplyPeriodicCatalogRefresh` to your methods)
- `crates/agent/src/supervisor/startup.rs` (already initializes fields and spawns periodic refresh + file watcher)

---

## 3. Step-by-Step Implementation

### Step 1: `crates/agent/src/supervisor/core/catalog_live.rs`
Implement all 5 `todo!()` methods on `impl Agents`:

1. `model_catalog_status(&self) -> crate::ModelCatalogStatus`:
   ```rust
   self.catalog_refresh
       .status(&self.catalog, &self.cfg.model_catalog)
   ```

2. `effective_catalog_url(&self) -> String`:
   ```rust
   self.catalog_url_override
       .clone()
       .unwrap_or_else(|| self.cfg.model_catalog.effective_url().to_owned())
   ```

3. `finish_live_catalog_refresh(&mut self, before: Arc<Catalog>, outcome: crate::catalog_refresh::CatalogFetchOutcome) -> crate::ModelCatalogRefreshResult`:
   - Match `outcome`:
     - `CatalogFetchOutcome::Updated { fetched_at_ms, .. }`:
       - Call `self.reload_catalog().await;`
       - Compute `let diff = models::catalog_live::diff_catalogs(&before, &self.catalog);`
       - If `!diff.is_empty()`, call `self.catalog_refresh.record_diff(fetched_at_ms, diff.clone());`
       - Determine wire `outcome = if diff.is_empty() { models::catalog_live::CatalogRefreshOutcome::NotModified } else { models::catalog_live::CatalogRefreshOutcome::Updated };`
       - Wait: what if `models.dev.json` updated prices or context limits without adding/removing model IDs? That IS still an `Updated` catalog payload! So keep `models::catalog_live::CatalogRefreshOutcome::Updated` whenever HTTP returned `200 OK` (`CatalogFetchOutcome::Updated`), and `CatalogRefreshOutcome::NotModified` when HTTP returned `304 Not Modified` (`CatalogFetchOutcome::NotModified`)! (Notice L4's `catalogToastText` checks `diff.length === 0` to print `"Model catalog is up to date"`, so both `304` and a `200` with 0 id diffs show `"Model catalog is up to date"` while still refreshing prices/limits!)
       - Return `ModelCatalogRefreshResult { outcome: models::catalog_live::CatalogRefreshOutcome::Updated, diff, status: self.model_catalog_status() }`.
     - `CatalogFetchOutcome::NotModified { .. }`:
       - No catalog reload needed; return `ModelCatalogRefreshResult { outcome: models::catalog_live::CatalogRefreshOutcome::NotModified, diff: Vec::new(), status: self.model_catalog_status() }`.

4. `refresh_login_provider_from_catalog(&mut self, name: &str) -> Result<RefreshedModels, String>`:
   - Snapshot `let before = self.catalog.clone();`.
   - Fetch via `let url = self.effective_catalog_url();`
   - `let outcome = self.catalog_refresh.fetch_and_persist(&url).await?;`
   - Call `let _ = self.finish_live_catalog_refresh(before.clone(), outcome).await;`
   - Compute `let (added, removed) = models::catalog_live::diff_provider(&before, &self.catalog, name);`
   - Return `self.refreshed(name, added, removed)`.
   - **CRITICAL:** Never calls `reset_provider_models`, never calls `crate::providers::remove_models`, never touches user `models.json`!

5. `reload_catalog_from_disk(&mut self)`:
   - Log `tracing::info!("reloading model catalog after disk change");`
   - Call `self.reload_catalog().await;`

### Step 2: `crates/agent/src/supervisor/core/providers.rs`
1. In `listed_providers(&self)`:
   Change:
   ```rust
   .filter(|p| Catalog::is_bundled(&p.id) || custom.contains(&p.id))
   ```
   to:
   ```rust
   .filter(|p| {
       Catalog::is_bundled(&p.id)
           || models::ROUTABLE.contains(&p.id.as_str())
           || custom.contains(&p.id)
   })
   ```
2. In `reload_catalog(&mut self)`:
   After notifying live native sessions with `CatalogChanged(self.catalog.clone())`, add:
   ```rust
   self.catalog_generation = self.catalog_generation.saturating_add(1);
   let source = models::catalog_live::active_source(&self.rt.data_dir);
   let fetched_at_ms = models::catalog_live::read_meta(&self.rt.data_dir).fetched_at_ms;
   self.rt
       .publish(AgentEvent::ModelCatalogChanged {
           generation: self.catalog_generation,
           source,
           fetched_at_ms,
       })
       .await;
   ```
3. In `refresh_provider_models(&mut self, name: &str)`:
   - Update its doc comment to reflect that a login kind or account without an API key refreshes from the live `models.dev` catalog and never drops user `models.json` entries.
   - Replace lines 544-547:
     ```rust
     (_, None) => {
         let mut reset = self.reset_provider_models(Some(name)).await?;
         return reset.pop().ok_or_else(|| format!("no provider {name}"));
     }
     ```
     with:
     ```rust
     (_, None) => {
         return self.refresh_login_provider_from_catalog(name).await;
     }
     ```
   - Update comment on line 414 (`provider_info`) from `(lists with its key, else resets to the bundled list)` to `(lists with its key, else refreshes from the live models.dev catalog)`.

### Step 3: Update `crates/agent/src/supervisor/tests/providers.rs`
Around lines 637-642 inside `accounts_share_the_kind_and_have_their_own_credentials`:
Previously:
```rust
// No key: a refresh is that reset.
listed(&mut a, "anthropic-work");
a.reload_catalog().await;
let r = a.refresh_provider_models("anthropic-work").await.unwrap();
assert_eq!(r.removed, ["zz-listed"]);
assert!(a.catalog.get("anthropic-work/zz-listed").is_none());
```
Update this section to test the new T-875 contract:
- Start a local `wiremock::MockServer::start().await` serving a minimal `models.dev` payload for `"anthropic"` that adds `"claude-opus-5-6"` (plus existing models).
- Pin `a.set_test_catalog_url(Some(server.uri()));`.
- Keep `listed(&mut a, "anthropic-work"); a.reload_catalog().await;`.
- Call `let r = a.refresh_provider_models("anthropic-work").await.unwrap();`.
- Assert:
  - `a.catalog.get("anthropic-work/zz-listed").is_some()` (user `models.json` entry was NOT dropped!),
  - `a.catalog.get("anthropic-work/claude-opus-5-6").is_some()` (newly fetched model from `models.dev` appeared on the account alias!),
  - `r.added.contains(&"claude-opus-5-6".to_owned())`.
- Reset `a.set_test_catalog_url(None);` afterward so the rest of the test is unaffected.

### Step 4: `crates/tui/src/components/models.rs`
1. In `Models::declaration(&self)`:
   Change `variants: &["FavoriteModelsChanged"]` to:
   ```rust
   variants: &["FavoriteModelsChanged", "ModelCatalogChanged"],
   ```
2. Add a variant to `pub enum Msg` in `crates/tui/src/components/models.rs`:
   ```rust
   /// The engine's live model catalog reloaded; refresh the open picker if mounted.
   CatalogChanged,
   ```
3. In `Models::decode(&self, event: &TopicEvent, core: &CoreView<'_>) -> Option<Msg>`:
   - Handle `AgentEvent::ModelCatalogChanged { .. }` in BOTH the `core.agent` fast path AND the `event.event()["type"]` JSON fallback path, returning `Some(Msg::CatalogChanged)`.
4. In `Models::update(&mut self, input: Input<'_, Msg>, cx: &mut Cx<'_, '_, Msg>)`:
   - Handle `Input::Message(Msg::CatalogChanged)`:
     - If `self.menu.is_some()` (the `/model` picker is currently open), re-issue `Self::request(Request::ListModels, cx)` so the picker refreshes its items live!
     - If `self.menu.is_none()`, do nothing (the next open already calls `Request::ListModels`).
   - Verify how `Msg::Models(Vec<ModelInfo>)` updates `self.menu` when `self.menu` is already `Some(...)` (read lines 655-820 of `crates/tui/src/components/models.rs` first!): if `Msg::Models` currently only populates `self.menu` when `self.pending.take()` is `Some`, add a branch `else if let Some(menu) = self.menu.as_mut()` that replaces `menu.items = items` and clamps `menu.cursor` safely!

---

## 4. Tests to Write (`crates/agent/src/supervisor/tests/catalog_live.rs`)

1. `live_catalog_refresh_reloads_catalog_costs_and_broadcasts_event`
   - Start a `wiremock::MockServer` returning `models.dev` JSON with `anthropic/claude-opus-5-6` (context 1_000_000, cost input 5.0 / output 25.0) and `ETag: "\"rev1\""`.
   - Subscribe to `a.rt.subscribe_raw()` (or `a.rt.events()` — check how `supervisor/tests/providers.rs` captures `AgentEvent::FavoriteModelsChanged` / `DefaultModelChanged`!).
   - Pin `a.set_test_catalog_url(Some(server.uri()))`.
   - Run `let outcome = a.catalog_refresh.fetch_and_persist(&a.effective_catalog_url()).await.unwrap();` and `let res = a.finish_live_catalog_refresh(before, outcome).await;`.
   - Assert:
     - `res.outcome == models::catalog_live::CatalogRefreshOutcome::Updated`
     - `res.diff` contains `provider == "anthropic"` with `"claude-opus-5-6"` in `added`
     - `a.catalog.get("anthropic/claude-opus-5-6").is_some()`
     - `res.status.source == models::catalog_live::CatalogSource::Fetched`
     - `AgentEvent::ModelCatalogChanged { generation: 1, source: CatalogSource::Fetched, .. }` was published on `a.rt`.
2. `subscription_login_refresh_preserves_user_models_json_and_picks_up_new_models`
   - Write a user entry `anthropic/hand-added` into `dir/models.json` and reload.
   - Start wiremock returning `anthropic/claude-opus-5-6` and `anthropic/claude-sonnet-5-6`.
   - Call `a.refresh_provider_models("anthropic").await.unwrap()` (no API key!).
   - Assert BOTH `anthropic/hand-added` AND `anthropic/claude-opus-5-6` AND `anthropic/claude-sonnet-5-6` exist in `a.catalog`!
   - Assert `r.added` includes `"claude-opus-5-6"` and `"claude-sonnet-5-6"`, and `r.removed` does NOT include `"hand-added"`.
3. `external_models_json_edit_reloads_live_without_restart`
   - Write `anthropic/live-edited` into `dir/models.json`.
   - Call `a.reload_catalog_from_disk().await`.
   - Assert `a.catalog.get("anthropic/live-edited").is_some()` and `AgentEvent::ModelCatalogChanged` was emitted with incremented `generation`.
4. `failed_refresh_keeps_last_good_catalog_and_surfaces_error_in_status`
   - First succeed with `200 OK` (`claude-opus-5-6`).
   - Switch mock to `403 Forbidden`.
   - Assert `a.refresh_provider_models("anthropic").await` returns `Err("HTTP 403 Forbidden")`.
   - Assert `a.catalog.get("anthropic/claude-opus-5-6").is_some()` (last good catalog preserved!).
   - Assert `let st = a.model_catalog_status(); st.source == CatalogSource::Fetched && st.last_error.as_deref() == Some("HTTP 403 Forbidden")`.

---

## 5. Acceptance Criteria

- [ ] No `todo!()` left in `crates/agent/src/supervisor/core/catalog_live.rs`.
- [ ] `reload_catalog` increments `catalog_generation` and publishes `AgentEvent::ModelCatalogChanged`.
- [ ] Subscription (no-key) `refresh_provider_models` refreshes from `models.dev` and NEVER calls `reset_provider_models` or drops user `models.json` entries.
- [ ] Existing test in `crates/agent/src/supervisor/tests/providers.rs` updated cleanly for the new contract.
- [ ] TUI `Models` component listens to `ModelCatalogChanged` and refreshes open pickers live.
- [ ] All 4 tests in `crates/agent/src/supervisor/tests/catalog_live.rs` are complete.
- [ ] Only owned files were modified.
