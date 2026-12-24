# Lane L2: `crates/agent` — HTTP Fetcher, Periodic Background Refresh, & Live File Watcher

**Feature:** Live Model Catalog (T-875, design doc `docs/design/256-modelcat-plan.md`)  
**Worker rules:** Do NOT ask questions. Do NOT run `cargo build`, `cargo check`, `cargo test`, or `npm`/`bun`. Edit ONLY your owned files.

---

## 1. Goal

Implement `crates/agent/src/catalog_refresh.rs`:

1. `CatalogRefreshCoordinator::status` — build read-only `ModelCatalogStatus` from `models.dev.meta.json`, active `Catalog`, and `ModelCatalogConfig`.
2. `CatalogRefreshCoordinator::fetch_and_persist` — single-flight conditional GET (`If-None-Match`) against `models.dev` with the house `User-Agent`, strict timeouts and 32 MiB body cap, atomic writes to `models.dev.json` + `models.dev.meta.json`, and fail-safe error recording that NEVER touches `models.dev.json` on failure.
3. `CatalogRefreshCoordinator::record_diff` — persist `last_changed_at_ms` and `last_diff` into `models.dev.meta.json`.
4. `CatalogRefreshCoordinator::spawn_periodic_refresh` — off-boot-path periodic conditional GET loop (default 24h, hourly wall-clock check for laptop sleep/wake).
5. `CatalogRefreshCoordinator::spawn_file_watcher` — atomic-rename-safe 2-second stat watcher over `<data_dir>/models.dev.json` and `<data_dir>/models.json` with 250 ms settle debounce and self-write suppression.
6. Comprehensive `#[cfg(test)] mod tests` using `wiremock` (already in `crates/agent/Cargo.toml` dev-dependencies).

---

## 2. File Ownership

### OWNED files (edit ONLY this file)
- `crates/agent/src/catalog_refresh.rs`

### READ-ONLY files (read for context; DO NOT edit)
- `docs/design/256-modelcat-plan.md`
- `crates/models/src/catalog_live.rs` (frozen types and functions you call)
- `crates/agent/src/lib.rs` (frozen `ModelCatalogConfig`, `ModelCatalogStatus`, `ModelCatalogRefreshResult`, `ReloadCatalogFromDisk`, `ApplyPeriodicCatalogRefresh`)
- `crates/agent/Cargo.toml` (available deps: `reqwest`, `tokio`, `tokio-util`, `parking_lot`, `chrono`, `tracing`, `kameo`, `models`, `platform`, and dev-deps `wiremock`, `tempfile`)

---

## 3. Frozen Contract

Keep all existing public constants, structs, enum variants, and method signatures in `crates/agent/src/catalog_refresh.rs` unchanged!

### Frozen Literal Error Strings (design 256 §5.4)
- HTTP non-2xx error:
  ```rust
  format!(
      "HTTP {} {}",
      status.as_u16(),
      status.canonical_reason().unwrap_or("error")
  )
  ```
  (e.g., `"HTTP 403 Forbidden"`, `"HTTP 500 Internal Server Error"`).
- Timeout error (when `err.is_timeout()`):
  ```rust
  format!(
      "models.dev request timed out after {}s",
      FETCH_REQUEST_TIMEOUT.as_secs()
  )
  ```
- Oversized body error (when response exceeds `models::catalog_live::MAX_CATALOG_BYTES`):
  ```rust
  format!(
      "models.dev response exceeds {} MiB limit",
      models::catalog_live::MAX_CATALOG_BYTES / (1024 * 1024)
  )
  ```
- Empty catalog error (comes from `models::catalog_live::trim_models_dev`):
  `"models.dev catalog is empty"`

---

## 4. Step-by-Step Implementation

### Helper: current Unix ms
```rust
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
```

### Step 1: `status(&self, catalog: &Catalog, cfg: &ModelCatalogConfig) -> ModelCatalogStatus`
1. Read `meta = models::catalog_live::read_meta(&self.data_dir)`.
2. Compute `source = models::catalog_live::active_source(&self.data_dir)`.
3. Compute `(provider_count, model_count) = catalog.counts()`.
4. Return:
   ```rust
   ModelCatalogStatus {
       source,
       fetched_at_ms: meta.fetched_at_ms,
       last_attempt_at_ms: meta.last_attempt_at_ms,
       last_error: meta.last_error,
       last_error_at_ms: meta.last_error_at_ms,
       etag: meta.etag,
       provider_count,
       model_count,
       auto_refresh: cfg.auto_refresh && cfg.refresh_interval_hours > 0,
       refresh_interval_hours: cfg.refresh_interval_hours,
       refreshing: self.is_refreshing(),
       last_changed_at_ms: meta.last_changed_at_ms,
       last_diff: meta.last_diff,
   }
   ```

### Step 2: `fetch_and_persist(&self, url: &str) -> Result<CatalogFetchOutcome, String>`
1. Acquire `let _guard = self.refresh_lock.lock().await;` (single-flight).
2. Set `self.refreshing.store(true, Ordering::Release);` and use a small RAII `Drop` guard struct so `self.refreshing.store(false, Ordering::Release)` ALWAYS runs even on early return or panic!
3. Read current `let mut meta = models::catalog_live::read_meta(&self.data_dir);`.
4. Compute `let attempt_ms = now_ms(); meta.last_attempt_at_ms = Some(attempt_ms);`.
5. Decide whether to send `If-None-Match`:
   - Only send `If-None-Match` when `meta.etag` is `Some(ref etag)` AND `models::catalog_live::fetched_path(&self.data_dir).is_file()` (if the user deleted `models.dev.json`, never send a stale ETag that would yield `304` with no cached file!).
6. Build a `reqwest::Client`:
   ```rust
   let client = reqwest::Client::builder()
       .user_agent(Self::user_agent())
       .connect_timeout(FETCH_CONNECT_TIMEOUT)
       .timeout(FETCH_REQUEST_TIMEOUT)
       .build()
       .map_err(|e| format!("models.dev HTTP client: {e}"))?;
   ```
7. Build GET request with `.header(reqwest::header::ACCEPT, "application/json")`, plus `.header(reqwest::header::IF_NONE_MATCH, etag)` when eligible.
8. Send the request and handle errors via a helper closure/function that records `meta.last_error = Some(err.clone()); meta.last_error_at_ms = Some(now_ms()); let _ = models::catalog_live::write_meta(&self.data_dir, &meta); Err(err)`:
   - Transport error: if `e.is_timeout()` → frozen timeout string; else `format!("models.dev fetch failed: {e}")`.
   - `StatusCode::NOT_MODIFIED` (304):
     - Extract optional new ETag from response headers (`ETAG` → `.to_str().ok().map(str::to_owned)`).
     - `let done_ms = now_ms();`
     - `meta.fetched_at_ms = Some(done_ms);`
     - If `new_etag.is_some()` { `meta.etag = new_etag;` }
     - `meta.last_error = None; meta.last_error_at_ms = None;`
     - Persist `meta` (`write_meta`); ignore/log warning on meta write error or propagate? Propagate `write_meta` error if it fails, else return `Ok(CatalogFetchOutcome::NotModified { etag: meta.etag.clone(), fetched_at_ms: done_ms })`.
     - **DO NOT touch `models.dev.json`!**
   - Non-success status (`!resp.status().is_success()`):
     - Record frozen HTTP error string `"HTTP {code} {reason}"` in `meta` and return `Err(...)`. **DO NOT touch `models.dev.json`!**
   - `200 OK` (success):
     - Check optional `Content-Length`: if `resp.content_length().is_some_and(|n| n as usize > models::catalog_live::MAX_CATALOG_BYTES)` → record frozen oversized error and return `Err`.
     - Stream chunks (`while let Some(chunk) = resp.chunk().await ...`) into a `Vec<u8>` checking `buf.len() + chunk.len() > MAX_CATALOG_BYTES` before extending (so a chunked response without `Content-Length` cannot OOM!).
     - Convert bytes to UTF-8 (`String::from_utf8(buf).map_err(|e| format!("models.dev invalid UTF-8: {e}"))`).
     - Project and validate via `models::catalog_live::trim_models_dev(&body)`. On `Err(e)`, record `e` in `meta` and return `Err(e)` — **DO NOT touch `models.dev.json`!**
     - Extract ETag header (`resp.headers().get(reqwest::header::ETAG).and_then(|v| v.to_str().ok()).map(str::to_owned)`).
     - Call `self.mark_self_write();` right before AND right after `models::catalog_live::write_fetched_catalog(&self.data_dir, &providers)` (so the file watcher sees the suppression stamp cleanly).
     - Update `meta`:
       - `let done_ms = now_ms();`
       - `meta.fetched_at_ms = Some(done_ms);`
       - `meta.etag = new_etag.clone();`
       - `meta.last_error = None;`
       - `meta.last_error_at_ms = None;`
     - Write `meta` via `models::catalog_live::write_meta(&self.data_dir, &meta)`.
     - Return `Ok(CatalogFetchOutcome::Updated { etag: new_etag, fetched_at_ms: done_ms })`.

### Step 3: `record_diff(&self, changed_at_ms: u64, diff: Vec<ProviderCatalogDiff>)`
1. Read `mut meta = models::catalog_live::read_meta(&self.data_dir)`.
2. `meta.last_changed_at_ms = Some(changed_at_ms);`
3. `meta.last_diff = diff;`
4. If `let Err(e) = models::catalog_live::write_meta(&self.data_dir, &meta)`, log `tracing::warn!(error = %e, "failed to persist models.dev catalog diff")`.

### Step 4: `spawn_periodic_refresh(...)`
1. If `cfg.effective_interval().is_none()`, return immediately (do not spawn a task).
2. Let `interval = cfg.effective_interval().unwrap();` and `url = cfg.effective_url().to_owned();`.
3. Spawn a `tokio::spawn` task:
   - Wait `INITIAL_REFRESH_DELAY` with `tokio::select! { () = shutdown.cancelled() => return, () = tokio::time::sleep(INITIAL_REFRESH_DELAY) => {} }`.
   - Loop:
     - Check whether refresh is due:
       - Read `meta = models::catalog_live::read_meta(coordinator.data_dir())`.
       - Due if `!models::catalog_live::fetched_path(coordinator.data_dir()).is_file()`, OR `meta.fetched_at_ms` is `None`, OR `now_ms().saturating_sub(meta.fetched_at_ms.unwrap()) >= interval.as_millis() as u64`.
     - If due:
       - Call `coordinator.fetch_and_persist(&url).await`:
         - `Ok(outcome)` → `tracing::info!(?outcome, "periodic models.dev catalog refresh finished");` and if `matches!(outcome, CatalogFetchOutcome::Updated { .. })`, send `let _ = agents.tell(crate::ApplyPeriodicCatalogRefresh { outcome }).await;`.
         - `Err(e)` → `tracing::warn!(error = %e, "periodic models.dev catalog refresh failed; keeping last good catalog");`.
     - Sleep `PERIODIC_CHECK_EVERY` (or `interval.min(PERIODIC_CHECK_EVERY)`) in `tokio::select!` with `shutdown.cancelled()`.

### Step 5: `spawn_file_watcher(...)`
1. Define a private helper `FileFingerprint`:
   ```rust
   #[derive(Clone, Copy, Debug, PartialEq, Eq)]
   struct FileFingerprint {
       exists: bool,
       len: u64,
       modified: Option<std::time::SystemTime>,
   }

   fn fingerprint(path: &std::path::Path) -> FileFingerprint {
       match std::fs::metadata(path) {
           Ok(m) => FileFingerprint {
               exists: true,
               len: m.len(),
               modified: m.modified().ok(),
           },
           Err(_) => FileFingerprint {
               exists: false,
               len: 0,
               modified: None,
           },
       }
   }
   ```
2. Watch BOTH `models::catalog_live::fetched_path(&data_dir)` (`models.dev.json`) and `data_dir.join("models.json")`.
3. Capture initial pair `(last_fetched, last_user)`.
4. Spawn `tokio::spawn` loop:
   - `tokio::select! { () = shutdown.cancelled() => return, () = tokio::time::sleep(FILE_WATCH_POLL) => {} }`
   - Re-read `(cur_fetched, cur_user)`.
   - If `(cur_fetched, cur_user) == (last_fetched, last_user)` → continue.
   - Wait `FILE_WATCH_DEBOUNCE` (cancelled-aware) and re-read `(cur_fetched, cur_user)` so an in-progress editor save settles.
   - Check self-write suppression:
     - If `cur_user == last_user` (only `models.dev.json` changed) AND `coordinator.is_recent_self_write(FILE_WATCH_POLL + Duration::from_secs(1))`:
       - Update `(last_fetched, last_user) = (cur_fetched, cur_user)` and continue without redundant reload!
     - Otherwise update `(last_fetched, last_user) = (cur_fetched, cur_user)` and send `if agents.tell(crate::ReloadCatalogFromDisk).await.is_err() { return; }`.

Also write a small testable helper `pub(crate) fn is_refresh_due(data_dir: &std::path::Path, interval: Duration, now_ms: u64) -> bool` so the due-check logic has direct unit tests!

---

## 5. Tests to Write (`#[cfg(test)] mod tests` in `crates/agent/src/catalog_refresh.rs`)

Use `wiremock::{Mock, MockServer, ResponseTemplate}` and `wiremock::matchers::{header, header_exists, method}`:

1. `fetch_200_persists_trimmed_catalog_etag_and_sends_user_agent`
   - Mock asserts `GET`, `User-Agent` starts with `theuth/`, `Accept: application/json`, returns `200 OK` with `ETag: "\"v1\""` and a minimal valid models.dev JSON containing `anthropic/claude-opus-5-6` and a non-routable provider.
   - Verify `CatalogFetchOutcome::Updated`, `models.dev.json` exists and loads `anthropic/claude-opus-5-6`, `models.dev.meta.json` has `etag == Some("\"v1\"")`, `fetched_at_ms.is_some()`, `last_error.is_none()`.
2. `fetch_304_keeps_existing_catalog_and_updates_timestamp`
   - Seed `models.dev.json` + meta with `etag = Some("\"v1\"")`.
   - Mock matches `If-None-Match: "\"v1\""` and returns `304 Not Modified`.
   - Verify `CatalogFetchOutcome::NotModified`, `models.dev.json` bytes are unchanged, `fetched_at_ms` updated, `last_error == None`.
3. `fetch_omits_etag_when_cached_file_was_deleted`
   - Seed `models.dev.meta.json` with `etag = Some("\"v1\"")` but NO `models.dev.json`.
   - Mock expects NO `If-None-Match` header and returns `200 OK`.
   - Verify `CatalogFetchOutcome::Updated` and `models.dev.json` recreated.
4. `fetch_403_and_500_preserve_last_good_catalog_and_record_error`
   - First fetch `200 OK` writes `models.dev.json` with `claude-opus-5-6`.
   - Second fetch returns `403 Forbidden`.
   - Verify `Err("HTTP 403 Forbidden")`, `models.dev.json` still contains `claude-opus-5-6`, `meta.last_error == Some("HTTP 403 Forbidden")`, `meta.last_error_at_ms.is_some()`.
5. `fetch_malformed_and_empty_json_preserve_last_good_catalog`
   - Seed valid `models.dev.json`.
   - Mock returns `200 OK` with `{"anthropic":` (truncated) and then `{}` (empty).
   - Verify both return `Err(...)` (empty returns `"models.dev catalog is empty"`), `models.dev.json` untouched, `meta.last_error` populated.
6. `is_refresh_due_handles_missing_stale_and_fresh`
   - Missing `models.dev.json` → due; `fetched_at_ms = None` → due; fresh (1h old vs 24h interval) → not due; stale (25h old vs 24h interval) → due.
7. `status_reflects_bundled_vs_fetched_and_error`
   - Empty dir → `source == CatalogSource::Bundled`, `fetched_at_ms == None`. After valid fetch → `CatalogSource::Fetched`, counts match `catalog.counts()`. After failed fetch → `source == CatalogSource::Fetched` AND `last_error == Some(...)`.

---

## 6. Acceptance Criteria

- [ ] No `todo!()` left in `crates/agent/src/catalog_refresh.rs`.
- [ ] All error strings match the frozen contract in design 256 §5.4 verbatim.
- [ ] `refreshing` flag is guaranteed to reset to `false` on every code path (including errors).
- [ ] `models.dev.json` is NEVER overwritten or deleted on any failed fetch.
- [ ] Single-flight `refresh_lock` serializes concurrent refreshes.
- [ ] All 7 unit tests in `crates/agent/src/catalog_refresh.rs` are complete and use only workspace dev-deps (`wiremock`, `tempfile` or `crate::test_dir`).
- [ ] Only `crates/agent/src/catalog_refresh.rs` was modified.
