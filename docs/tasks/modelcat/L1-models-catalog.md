# Lane L1: `crates/models` — Live `models.dev` Projection, 3-Layer Merge, Metadata & Diff

**Feature:** Live Model Catalog (T-875, design doc `docs/design/255-modelcat-plan.md`)  
**Worker rules:** Do NOT ask questions. Do NOT run `cargo build`, `cargo check`, `cargo test`, or `npm`/`bun`. Edit ONLY your owned files.

---

## 1. Goal

Implement the pure, network-free live catalog layer in `crates/models`:

1. Project raw `https://models.dev/api.json` payloads into `BTreeMap<String, Provider>` via one shared function `trim_models_dev`, and reuse it in `crates/models/src/bin/trim.rs`.
2. Parse `<data_dir>/models.dev.json` seamlessly whether it holds the trimmed map written by theuth OR a raw `models.dev/api.json` dropped manually by a user.
3. Implement 3-layer merge (`bundled < fetched models.dev.json < user models.json`) with offline/corrupt/empty resilience.
4. Implement atomic disk read/write for `models.dev.json` and `models.dev.meta.json`.
5. Implement deterministic per-provider diffing (`diff_catalogs`, `diff_provider`).
6. Write thorough unit/integration tests in `crates/models/tests/live_catalog.rs`.

---

## 2. File Ownership

### OWNED files (create or edit ONLY these)
- `crates/models/src/catalog_live.rs` (fill in all `todo!()` bodies; keep all frozen public names, types, derives, and signatures intact)
- `crates/models/src/bin/trim.rs` (delegate projection to `models::catalog_live::trim_models_dev`)
- `crates/models/tests/live_catalog.rs` (new integration test suite)

### READ-ONLY files (read for context; DO NOT edit)
- `docs/design/255-modelcat-plan.md`
- `crates/models/src/lib.rs` (already declares `pub mod catalog_live;`, calls `catalog_live::load_fetched_overlay` + `catalog_live::apply_fetched_layer` in `Catalog::load_accounts`, exposes `pub(crate) fn populate_cache_write_1h`, and exposes `Catalog::counts`)
- `crates/models/Cargo.toml`
- `crates/platform/src/files.rs` (`platform::files::write_atomic`)

---

## 3. Frozen Contract

Do NOT rename, remove, or change the signatures/derives/serde attributes of any public item already defined in `crates/models/src/catalog_live.rs`:

- Constants: `DEFAULT_MODELS_DEV_URL`, `MODELS_DEV_FILE`, `MODELS_DEV_META_FILE`, `MAX_CATALOG_BYTES`
- Types: `CatalogSource`, `CatalogRefreshOutcome`, `ProviderCatalogDiff`, `CatalogMeta`
- Functions:
  - `fetched_path(data_dir: &Path) -> PathBuf`
  - `meta_path(data_dir: &Path) -> PathBuf`
  - `trim_models_dev(raw: &str) -> Result<BTreeMap<String, Provider>, String>`
  - `parse_fetched_file(raw: &str) -> Result<BTreeMap<String, Provider>, String>`
  - `load_fetched_overlay(data_dir: &Path) -> Option<BTreeMap<String, Provider>>`
  - `active_source(data_dir: &Path) -> CatalogSource`
  - `apply_fetched_layer(base: &mut BTreeMap<String, Provider>, fetched: BTreeMap<String, Provider>)`
  - `write_fetched_catalog(data_dir: &Path, providers: &BTreeMap<String, Provider>) -> Result<(), String>`
  - `read_meta(data_dir: &Path) -> CatalogMeta`
  - `write_meta(data_dir: &Path, meta: &CatalogMeta) -> Result<(), String>`
  - `diff_catalogs(before: &Catalog, after: &Catalog) -> Vec<ProviderCatalogDiff>`
  - `diff_provider(before: &Catalog, after: &Catalog, provider: &str) -> (Vec<String>, Vec<String>)`

### Frozen Literal Error String
- Empty catalog error MUST be the exact string: `"models.dev catalog is empty"`

---

## 4. Step-by-Step Implementation

### Step 1: `trim_models_dev(raw: &str)` in `crates/models/src/catalog_live.rs`
1. Deserialize `raw` as `BTreeMap<String, serde_json::Value>`; return `Err(format!("parse models.dev catalog: {e}"))` on JSON error.
2. Iterate `(id, value)` in `all`:
   - Skip any `id` not in `crate::ROUTABLE`.
   - Deserialize `Provider::deserialize(&value)`; on error return `Err(format!("provider {id}: {e}"))`.
   - If `p.id.is_empty()`, set `p.id = id.clone()`.
   - For `"opencode"`, retain models where `crate::zen_override(mid) != Some(None)`.
   - For each `(mid, m)` in `&mut p.models`:
     - Let `raw_m = &value["models"][mid.as_str()]`.
     - Set `m.image = raw_m["modalities"]["input"].as_array().is_some_and(|inputs| inputs.iter().any(|v| v == "image"))`.
     - Set `m.protocol = Some(match (id.as_str(), crate::zen_override(mid)) { ("opencode", Some(Some(proto))) => proto, _ => crate::Protocol::from_npm(raw_m["provider"]["npm"].as_str().or(value["npm"].as_str())) })`.
     - Set `m.canonical = raw_m["canonical_model_id"].as_str().map(str::to_owned)`.
   - Insert `(id, p)` into `kept` if `!p.models.is_empty()`.
3. Call `crate::populate_cache_write_1h(&mut kept)`.
4. If `kept.is_empty()` or `kept.values().all(|p| p.models.is_empty())`, return `Err("models.dev catalog is empty".to_owned())`.
5. Return `Ok(kept)`.

### Step 2: `parse_fetched_file(raw: &str)` in `crates/models/src/catalog_live.rs`
1. Parse `raw` as `BTreeMap<String, serde_json::Value>` (return `Err(format!("parse models.dev.json: {e}"))` on error).
2. Detect whether `raw` is a **raw** `models.dev/api.json` payload:
   - True if ANY top-level key is not in `crate::ROUTABLE`, OR ANY provider object has an `"npm"` field, OR ANY model object inside `value["models"]` has a `"modalities"` field.
3. If raw: delegate directly to `trim_models_dev(raw)`.
4. Otherwise (already trimmed `BTreeMap<String, Provider>`):
   - Deserialize `BTreeMap<String, Provider>` from `raw` (`Err(format!("parse models.dev.json: {e}"))` on error).
   - Keep only non-empty providers (`providers.retain(|_, p| !p.models.is_empty())`).
   - Reject if empty with `Err("models.dev catalog is empty".to_owned())`.
   - Call `crate::populate_cache_write_1h(&mut providers)`.
   - Return `Ok(providers)`.

### Step 3: `load_fetched_overlay(data_dir: &Path)`
1. Compute `path = fetched_path(data_dir)`.
2. Read with `std::fs::read_to_string(&path)`:
   - `Err(e) if e.kind() == std::io::ErrorKind::NotFound` → return `None` silently.
   - `Err(e)` → `tracing::warn!(path = %path.display(), error = %e, "ignoring unreadable models.dev.json"); return None`.
   - `Ok(text)` → call `parse_fetched_file(&text)`:
     - `Ok(map)` → `Some(map)`
     - `Err(e)` → `tracing::warn!(path = %path.display(), error = %e, "ignoring invalid models.dev.json"); None`.

### Step 4: `apply_fetched_layer(base, fetched)`
1. For `(pid, mut p)` in `fetched`:
   - If `p.models.is_empty()` { continue; }
   - If `p.id.is_empty()` { `p.id = pid.clone();` }
   - If let `Some(existing)` = `base.get(&pid)`:
     - If `p.name.is_empty()` { `p.name = existing.name.clone();` }
     - If `p.env.is_empty()` { `p.env = existing.env.clone();` }
   - `base.insert(pid, p);`

### Step 5: Disk I/O (`write_fetched_catalog`, `read_meta`, `write_meta`)
1. `write_fetched_catalog(data_dir, providers)`:
   - Ensure `data_dir` exists (`std::fs::create_dir_all(data_dir).map_err(|e| e.to_string())?`).
   - Serialize with `serde_json::to_string_pretty(providers)` + `'\n'`.
   - Write via `platform::files::write_atomic(&fetched_path(data_dir), text.as_bytes()).map_err(|e| e.to_string())`.
2. `read_meta(data_dir)`:
   - Read `meta_path(data_dir)`. Missing → `CatalogMeta::default()`. Unreadable or invalid JSON → `tracing::warn!` and return `CatalogMeta::default()`.
3. `write_meta(data_dir, meta)`:
   - Ensure `data_dir` exists.
   - Serialize with `serde_json::to_string_pretty(meta)` + `'\n'`.
   - Write via `platform::files::write_atomic(&meta_path(data_dir), text.as_bytes()).map_err(|e| e.to_string())`.

### Step 6: Diffing (`diff_catalogs`, `diff_provider`)
1. `diff_provider(before, after, provider)`:
   - Collect sorted `BTreeSet<&str>` of model ids for `provider` in `before` and `after` (empty set if provider absent).
   - `added`: `after_ids.difference(&before_ids).map(|s| (*s).to_owned()).collect()`
   - `removed`: `before_ids.difference(&after_ids).map(|s| (*s).to_owned()).collect()`
   - Return `(added, removed)`.
2. `diff_catalogs(before, after)`:
   - Collect `BTreeSet<&str>` of all provider ids from `before.providers()` and `after.providers()` where `before.alias_of(&p.id).is_none()` and `after.alias_of(&p.id).is_none()`.
   - For each `pid`, compute `(added, removed) = diff_provider(before, after, pid)`.
   - If `!added.is_empty() || !removed.is_empty()`, push `ProviderCatalogDiff { provider: pid.to_owned(), added, removed }`.
   - Since `BTreeSet` iterates in sorted order, output is already sorted by `provider`.

### Step 7: Update `crates/models/src/bin/trim.rs`
Replace the duplicated projection loop with a call to `models::catalog_live::trim_models_dev(&raw)`. Preserve exact stdout formatting (`serde_json::to_string_pretty(&kept)` + `'\n'`) and `ExitCode` error handling.

---

## 5. Tests to Write (`crates/models/tests/live_catalog.rs`)

Write tests using unique temp directories (`std::env::temp_dir().join(...)` cleaned up at end, or unique counter + pid so parallel tests never collide):

1. `trim_models_dev_filters_routable_maps_fields_and_applies_zen_overrides`
   - Includes a non-routable provider (`"unknown-vendor"`), `"anthropic"` (with `modalities.input: ["text", "image"]`, `npm: "@ai-sdk/anthropic"`, `cost` with `cache_write` verifying `cache_write_1h` is derived as `2 * input`), and `"opencode"` (with `"jev-1.13"` excluded, `"qwen3.7-max"` forced to `Protocol::Anthropic`, and `canonical_model_id`).
2. `trim_models_dev_rejects_empty_and_malformed_json`
   - `""`, `"{bad"`, `"{}"`, and `{"nonroutable": {...}}` all return `Err`; empty ones return exact `"models.dev catalog is empty"`.
3. `three_layer_merge_precedence_bundled_fetched_user`
   - Bundled has `anthropic/claude-sonnet-4-5`.
   - `models.dev.json` adds `anthropic/claude-opus-5-6` and removes an older bundled anthropic model; leaves `openai` absent from `models.dev.json`.
   - `models.json` overrides `anthropic/claude-opus-5-6` context limit to `999_999` and adds a custom user model `anthropic/my-custom-claude`.
   - Assert: `claude-opus-5-6` is present with user's `999_999` context; `my-custom-claude` survives; `openai/*` falls back to bundled; the model removed by `models.dev.json` is absent.
4. `raw_api_json_dropped_in_models_dev_json_loads_cleanly`
   - Writing raw `models.dev/api.json` (with `npm`, `modalities`, and a non-routable provider) directly to `<data_dir>/models.dev.json` loads and sets `image = true`, `protocol = Some(Protocol::Anthropic)`, and skips non-routable providers.
5. `corrupt_or_empty_models_dev_json_falls_back_to_bundled`
   - Truncated JSON `{"anthropic":` and empty `{}` both yield `active_source(&dir) == CatalogSource::Bundled` and full bundled catalog via `Catalog::load(&dir)`.
6. `meta_round_trip_and_corrupt_default`
   - `write_meta` + `read_meta` preserves all fields including `etag`, `last_error`, `last_diff`. Corrupt JSON returns `CatalogMeta::default()`.
7. `diff_catalogs_and_diff_provider_ignore_aliases_and_sort`
   - Verify `diff_catalogs` returns sorted providers, sorted `added`/`removed`, omits unchanged providers, and omits account aliases (`anthropic-work`). Verify `diff_provider` returns exact `(added, removed)`.

---

## 6. Acceptance Criteria

- [ ] No `todo!()` left in `crates/models/src/catalog_live.rs`.
- [ ] `crates/models/src/bin/trim.rs` delegates to `models::catalog_live::trim_models_dev`.
- [ ] Zero new dependencies in `crates/models/Cargo.toml` (network-free crate).
- [ ] All 7 tests in `crates/models/tests/live_catalog.rs` are complete, self-contained, and collision-free.
- [ ] Only owned files were created/modified.
