# Design 255: Live Model Catalog (`models.dev` Runtime Fetch & Live Reload)

**Board task:** T-875  
**Status:** Planned & contract frozen (branch `plan-modelcat`)  
**Date:** 2026-12-24  

## 1. Problem & Goal

Model releases (e.g., Anthropic's `claude-opus-5-6` and `claude-sonnet-5-6`) arrive faster than app releases. Previously:

1. `crates/models` compiled a single `models.dev` snapshot (`crates/models/data/models.json`) into the binary via `include_str!` and read `<data_dir>/models.json` only at startup or on explicit provider-model RPCs.
2. Calling `/provider refresh anthropic` (or clicking **Refresh models** on an OAuth subscription provider with no API key) hit the `(_, None)` branch in `Agents::refresh_provider_models`, which called `reset_provider_models(Some(name))`. That **deleted** the user's `models.json` block for that provider and reverted to the stale bundled snapshot, reporting `"no change"`.
3. Hand-editing `<data_dir>/models.json` required an engine restart to appear in the model picker, `list_models`, or the cost price table.

### Goals

- **Runtime `models.dev` fetch & cache:** Fetch `https://models.dev/api.json` at runtime using a normal User-Agent and conditional GET (`ETag` / `If-None-Match`), persist the trimmed catalog in `<data_dir>/models.dev.json` with fetch metadata in `<data_dir>/models.dev.meta.json`, and keep the bundled snapshot strictly as the offline fallback.
- **Three-layer merge precedence:** `bundled < fetched (models.dev.json) < user (models.json)`. User edits and limits always win.
- **Live reload without restart:** Replacing `models.dev.json` or editing `models.json` (either from a refresh or externally on disk) reloads the in-memory `Catalog`, updates `CostService` prices, `Endless`, role models, `ChildDefaultsView`, and every live native session actor, and broadcasts `AgentEvent::ModelCatalogChanged` so every connected Desktop/Web/iOS/TUI client refreshes its model picker immediately.
- **Periodic + manual refresh:** A sane automatic background refresh (default every 24 hours, conditional GET, off the boot critical path) plus a **Refresh model catalog** button in **Settings › Models › Providers** showing source, last-fetched time, per-provider additions/removals, and errors.
- **Fix subscription (OAuth) login refresh:** `/provider refresh <name>` on a login-only provider (no API key, e.g., Anthropic or xAI subscription) refreshes from `models.dev` and reports the per-provider diff instead of calling `reset_provider_models` — never dropping user `models.json` entries.
- **Fail-safe offline & error handling:** Offline network errors, HTTP 403/429/5xx responses, timeouts, truncated/malformed JSON, or empty payloads keep the last good catalog intact (never an empty catalog) and surface the error cleanly in Settings.

---

## 2. Decisions & Rationale

| ID | Decision | Rationale |
|----|----------|-----------|
| **D1** | **Keep `crates/models` network-free; put HTTP fetch, periodic scheduler, and file watcher in `crates/agent/src/catalog_refresh.rs`.** | Preserves design 02 §1 (`crates/models` has no `reqwest`/`tokio`), keeps `crates/models` fast and portable across desktop/iOS/CLI tools, and reuses `crates/agent`'s existing `reqwest`, `tokio`, `platform`, and `Agents` lifecycle. |
| **D2** | **Single projection function `models::catalog_live::trim_models_dev` shared by runtime fetch and `crates/models/src/bin/trim.rs`.** | Guarantees runtime-fetched `models.dev.json` and build-time `data/models.json` use identical `ROUTABLE` filtering, `zen_override`, `modalities.input -> image`, `npm -> protocol`, and `canonical_model_id -> canonical` rules. Zero schema drift. |
| **D3** | **Store trimmed `BTreeMap<String, Provider>` in `<data_dir>/models.dev.json` and metadata in `<data_dir>/models.dev.meta.json`.** | (1) `models.dev.json` is ~300 KB instead of multi-MB raw API JSON, preserving sub-1s startup (design 254). (2) Conditional `304 Not Modified` and error recordings touch only `models.dev.meta.json`, never rewriting or risking the last-good catalog file. (3) `parse_fetched_file` accepts **both** trimmed and raw `models.dev/api.json`, so a user who manually runs `curl -sL https://models.dev/api.json > ~/.theuth/models.dev.json` gets live reload automatically. |
| **D4** | **Layer 2 (`models.dev.json`) replaces Layer 1 (`BUNDLED`) per provider when the fetched provider has ≥1 model; bundled providers missing from `fetched` stay as fallback; Layer 3 (`models.json`) merges per model on top and always wins.** | Because `models.dev.json` is a full upstream snapshot, replacing per-provider allows both upstream additions **and** upstream removals to reflect accurately in diffs and pickers, while offline/partial fetches degrade safely and user overrides in `models.json` are never lost. |
| **D5** | **Use house User-Agent `theuth/<version> (+https://github.com/skymoore/theuth)` (matching `crates/web/src/engines/mod.rs`) plus `Accept: application/json`.** | `models.dev` (behind Cloudflare) returned HTTP 403 to default `Python-urllib/*` while accepting normal HTTP clients like `curl` and identifiable non-bot UAs. Using `platform::version::get()` follows theuth's existing convention without spoofing. |
| **D6** | **Atomic-rename-safe stat polling (every 2 seconds with 250 ms settle debounce) for `<data_dir>/models.dev.json` and `<data_dir>/models.json`.** | Works identically on macOS, Linux, Windows, and iOS without adding `notify` to `crates/agent` or suffering inode-detachment bugs when editors/atomic writers rename temp files over `models.json`. Ignores theuth's own atomic writes via a `self_write_stamp` to avoid duplicate reloads. |
| **D7** | **Periodic background refresh defaults to enabled (`auto_refresh: true`, `refresh_interval_hours: 24`), starting 15 seconds after boot (off the boot critical path) and waking hourly to check elapsed wall-clock time since `fetched_at_ms`.** | Zero network on cold launch (design 254). Hourly wake checks wall-clock elapsed time (`now_ms - fetched_at_ms >= interval_ms`), so a laptop waking from sleep refreshes promptly rather than resetting a 24 h monotonic timer. `refresh_interval_hours: 0` or `auto_refresh: false` disables it. |
| **D8** | **Subscription (OAuth) `/provider refresh <name>` without an API key refreshes from `models.dev` (preserving user `models.json`) and returns `RefreshedModels` for that provider.** | Fixes the T-875 bug where `(_, None)` called `reset_provider_models` and wiped user entries. Cursor (`list_cursor`) and OpenAI ChatGPT Codex (`list_codex`) continue to use their live subscription endpoints; Anthropic, xAI, and any other login kind without an API key refresh from `models.dev`. `ResetProviderModels` remains the explicit opt-in way to drop user `models.json` overrides. |
| **D9** | **Broadcast global `AgentEvent::ModelCatalogChanged { generation, source, fetched_at_ms }` on `agent.events@1` with `policy.always_wanted = true`.** | Matches `PauseAllChanged`: every connected Desktop, Web, iOS, and TUI client receives the event regardless of active session filter, invalidating `queryKeys.models`, `queryKeys.providers`, `queryKeys.modelCatalog`, and helper model queries immediately. |
| **D10** | **Place the `Model catalog` section at the top of **Settings › Models › Providers** (`ModelProviders.tsx`) and gate it with `useQuerySupport(['model_catalog_status', 'refresh_model_catalog'])` instead of `tab.required.methods`.** | Keeps the frozen 3-tab structure of Settings › Models (design 188 C0), places catalog refresh right beside provider refreshes, and degrades gracefully against older mesh engines without hiding the Providers tab. |

---

## 3. Data Files & Merge Rules

All files live in `<data_dir>` (e.g. `~/.theuth`, resolved via `rt.data_dir` — never hardcoded).

### 3.1 `<data_dir>/models.dev.json`

- Format: pretty-printed JSON `BTreeMap<String, models::Provider>` (identical schema to `crates/models/data/models.json`).
- Written atomically via `platform::files::write_atomic`.
- On read (`models::catalog_live::load_fetched_overlay`):
  - Missing file → `None` (bundled fallback, no warning).
  - Unreadable, truncated, invalid JSON, or empty (`providers.is_empty()` or 0 models total) → `tracing::warn!` and return `None` (bundled fallback).
  - Raw `models.dev/api.json` dropped manually by a user → detected and projected through `trim_models_dev` automatically.
- On failed HTTP fetch: **never modified or deleted**. The last-good `models.dev.json` remains active.

### 3.2 `<data_dir>/models.dev.meta.json`

```json
{
  "fetched_at_ms": 1798146000000,
  "last_attempt_at_ms": 1798146000000,
  "etag": "\"abc123\"",
  "last_error": null,
  "last_error_at_ms": null,
  "last_changed_at_ms": 1798146000000,
  "last_diff": [
    {
      "provider": "anthropic",
      "added": ["claude-opus-5-6", "claude-sonnet-5-6"],
      "removed": []
    }
  ]
}
```

- Missing or malformed `models.dev.meta.json` degrades to `CatalogMeta::default()` (all fields empty/None) with a warning; it never blocks catalog loading.
- Written atomically via `platform::files::write_atomic`.

### 3.3 Three-Layer Load Order (`Catalog::load_accounts`)

1. Start with `BUNDLED.clone()` (`crates/models/data/models.json`).
2. If `models::catalog_live::load_fetched_overlay(data_dir)` returns `Some(fetched)`, apply `models::catalog_live::apply_fetched_layer(&mut providers, fetched)`:
   - For each `(pid, mut p)` in `fetched`: if `p.models.is_empty()`, skip it (keep bundled fallback).
   - If `p.id.is_empty()`, set `p.id = pid.clone()`.
   - If `base` had `existing`, preserve `existing.name` / `existing.env` if `p` left them empty.
   - Insert `(pid, p)` into `base` (replacing bundled models for that provider so upstream removals apply).
3. Read `<data_dir>/models.json` and call existing `merge(&mut providers, user)` (user models override per model id; user provider metadata overrides if non-empty; user limits and custom providers always survive).
4. Expand account aliases (`accounts`), mark local providers + `ASSUMED_LOCAL_CONTEXT`, call `populate_cache_write_1h(&mut providers)`, and fill context-0 cloud gateway models from `closest()`.

---

## 4. Configuration (`config.yaml`)

Under `[agent]` (`AgentConfig::model_catalog: ModelCatalogConfig`):

```yaml
agent:
  model_catalog:
    auto_refresh: true
    refresh_interval_hours: 24
    # Optional override (mainly for self-hosted mirrors or tests); default is https://models.dev/api.json
    url: null
```

- `auto_refresh: bool` — default `true`.
- `refresh_interval_hours: u32` — default `24`. `0` disables automatic refresh even when `auto_refresh` is `true`. Values above `720` (30 days) are clamped to `720` when computing the schedule.
- `url: Option<String>` — default `None` (uses `models::catalog_live::DEFAULT_MODELS_DEV_URL = "https://models.dev/api.json"`). Never hardcoded to a local host.

---

## 5. Wire, RPC, Event & UI Contracts

### 5.1 Rust Types (`crates/models/src/catalog_live.rs` & `crates/agent/src/lib.rs`)

- `models::catalog_live::CatalogSource`: `#[serde(rename_all = "snake_case")]` → `"bundled" | "fetched"`.
- `models::catalog_live::CatalogRefreshOutcome`: `#[serde(rename_all = "snake_case")]` → `"updated" | "not_modified"`.
- `models::catalog_live::ProviderCatalogDiff`: `{ provider: String, added: Vec<String>, removed: Vec<String> }`.
- `models::catalog_live::CatalogMeta`: persisted sidecar struct.
- `agent::ModelCatalogStatus`:
  ```rust
  pub struct ModelCatalogStatus {
      pub source: models::catalog_live::CatalogSource,
      pub fetched_at_ms: Option<u64>,
      pub last_attempt_at_ms: Option<u64>,
      pub last_error: Option<String>,
      pub last_error_at_ms: Option<u64>,
      pub etag: Option<String>,
      pub provider_count: u32,
      pub model_count: u32,
      pub auto_refresh: bool,
      pub refresh_interval_hours: u32,
      pub refreshing: bool,
      pub last_changed_at_ms: Option<u64>,
      pub last_diff: Vec<models::catalog_live::ProviderCatalogDiff>,
  }
  ```
- `agent::ModelCatalogRefreshResult`:
  ```rust
  pub struct ModelCatalogRefreshResult {
      pub outcome: models::catalog_live::CatalogRefreshOutcome,
      pub diff: Vec<models::catalog_live::ProviderCatalogDiff>,
      pub status: ModelCatalogStatus,
  }
  ```

### 5.2 JSON-RPC Methods (`crates/agent/src/rpc_settings.rs` & `rpc_machines.rs`)

Both registered in `AgentSettingsApi` and `FORWARDABLE` in `rpc_machines.rs` (machine-scoped settings):

1. `model_catalog_status() -> ModelCatalogStatus`
   - Read-only; never hits the network.
2. `refresh_model_catalog() -> ModelCatalogRefreshResult`
   - Runs conditional GET against `models.dev` off the `Agents` mailbox (delegated reply + single-flight lock), writes `models.dev.json` + `models.dev.meta.json`, reloads `Agents` catalog & costs & sessions, emits `ModelCatalogChanged` if changed, and returns `{ outcome, diff, status }`.
   - On network/HTTP/parse error: records `last_error` + `last_error_at_ms` in `models.dev.meta.json`, keeps the last-good catalog active, and returns an RPC error with the exact failure message (e.g., `"HTTP 403 Forbidden"`).

### 5.3 Wire Event (`AgentEvent::ModelCatalogChanged` on `agent.events@1`)

```rust
ModelCatalogChanged {
    /// Monotonic catalog reload counter on this engine.
    generation: u64,
    /// Active base source after reload (`"fetched"` or `"bundled"`).
    source: models::catalog_live::CatalogSource,
    /// When the live catalog was last fetched (Unix ms); `None` when using bundled only.
    fetched_at_ms: Option<u64>,
}
```

- `AgentEvent::session()` returns `None` (global).
- `AgentEvent::policy()` sets `policy.always_wanted = true`.
- `crates/theuth/tests/wire_exposure.txt`: `agent.events#ModelCatalogChanged public`.

### 5.4 Frozen User-Facing Strings

All lanes MUST use these exact strings:

| Context | Exact String / Format |
|---------|-----------------------|
| Settings section title | `Model catalog` |
| Settings row label | `models.dev catalog` |
| Refresh button label | `Refresh model catalog` |
| Refresh button label while running | `Refreshing…` |
| Source label (`fetched`) | `Live catalog (models.dev)` |
| Source label (`bundled`) | `Bundled catalog (offline fallback)` |
| Last fetched (`null`) | `Never fetched` |
| Auto-refresh enabled | `Auto-refresh every {hours}h` |
| Auto-refresh disabled | `Auto-refresh off` |
| Error line prefix | `Last refresh failed: {error} (using last good catalog)` |
| Up-to-date diff / toast | `Model catalog is up to date` |
| Updated toast | `Model catalog updated (+{added}, −{removed} across {providers} {provider\|providers})` |
| Empty catalog parse error | `models.dev catalog is empty` |
| HTTP error format | `HTTP {status} {reason}` (e.g. `HTTP 403 Forbidden`) |
| Oversized response error | `models.dev response exceeds {max_mib} MiB limit` |
| Network timeout error | `models.dev request timed out after {secs}s` |

---

## 6. Subscription (OAuth) Login Refresh & `RefreshAllModels`

In `Agents::refresh_provider_models(&mut self, name: &str)`:

- `("cursor", _)` → unchanged (`list_cursor`).
- `("openai", _) if self.uses_codex_backend(name)` → unchanged (`list_codex`).
- `(_, None)` (e.g. `anthropic`, `anthropic-work`, `xai` without API key):
  1. Snapshot `before` model IDs for `name` from `self.catalog`.
  2. Call `self.refresh_live_catalog_inner().await?` (fetches `models.dev`, updates `models.dev.json` + meta, reloads catalog).
  3. Compute `(added, removed)` for `name` via `models::catalog_live::diff_provider(&before_catalog, &self.catalog, name)`.
  4. Return `self.refreshed(name, added, removed)` — **never** calls `reset_provider_models`, **never** deletes user `models.json` entries!
- `RefreshAllModels`:
  - Refreshes `models.dev` catalog once up front if any refreshable provider is a no-key login provider (avoiding duplicate fetches across `anthropic`, `anthropic-work`, `xai`), then refreshes remaining providers as before.

---

## 7. Live Reload & Client Propagation

1. **Engine (`Agents::reload_catalog`)**:
   - Loads 3-layer catalog via `load_catalog(&self.rt.data_dir, &self.auth)` (which picks up both `models.dev.json` and `models.json`).
   - Updates `self.catalog`, `self.sync_child_defaults()`, `self.costs.set_catalog(...)`, `self.endless.set_catalog(...)`, all 7 role-model slots (`title`, `polish`, `subagent`, `vision`, `escalate`, `approval`, `knowledge_harvester`), and sends `CatalogChanged(self.catalog.clone())` to every live native session actor.
   - Increments `self.catalog_generation += 1` and publishes `AgentEvent::ModelCatalogChanged { generation, source, fetched_at_ms }`.
2. **Desktop / Web / iOS UI (`crates/desktop/ui/src/lib/rpc.ts`)**:
   - `useInvalidateOn()` subscribes to `on("agent.events@1", 'ModelCatalogChanged', ...)`: calls `models()` (invalidates `queryKeys.models` and all helper model queries) plus invalidates `queryKeys.providers` and `queryKeys.modelCatalog`.
   - Every open chat's `ModelMenu` / `ModelCombobox` and Settings › Models tabs update immediately with zero restart.
3. **TUI (`crates/tui/src/components/models.rs`)**:
   - Adds `"ModelCatalogChanged"` to `Models::declaration().interests`.
   - When `ModelCatalogChanged` arrives while `self.menu.is_some()`, immediately re-issues `Request::ListModels` so an open `/model` picker refreshes live.

---

## 8. Platform Behaviour

- **macOS / Linux / Windows:** Full support — runtime HTTP fetch via `reqwest`, atomic file writes via `platform::files::write_atomic`, 2-second stat file watcher for external edits to `models.json` and `models.dev.json`, periodic 24 h refresh, live reload across all clients.
- **iOS:** Full support — `crates/models` stays pure Rust (no new OS deps), `reqwest` and stat-polling work identically inside the embedded iOS engine, and the shared React UI in `crates/desktop/ui` renders `<ModelCatalog />` automatically.
- **Offline / Air-gapped:** Startup uses cached `models.dev.json` if present, else `BUNDLED`. Failed periodic/manual refreshes preserve the existing catalog and record `last_error` in `models.dev.meta.json`.

---

## 9. Testing Strategy

- **L1 (`crates/models/tests/live_catalog.rs`):** `trim_models_dev` projection (routable filtering, `zen_override`, `image`, `protocol`, `canonical`), empty/corrupt rejection, raw-vs-trimmed `models.dev.json` auto-detection, 3-layer precedence (`bundled < fetched < user`), upstream removals reflected while user additions survive, `CatalogMeta` round-trip, `diff_catalogs` & `diff_provider`.
- **L2 (`crates/agent/src/catalog_refresh.rs` tests with `wiremock`):** HTTP 200 update + ETag persistence + User-Agent header check, HTTP 304 Not Modified preserves `models.dev.json` and updates `fetched_at_ms`, HTTP 403/500 preserves last-good catalog and records `last_error`, truncated/malformed JSON and empty `{}` rejected without touching `models.dev.json`, deleted `models.dev.json` omits stale `If-None-Match`, single-flight serialization, file watcher detecting external edits to `models.json` and `models.dev.json` while ignoring self-writes.
- **L3 (`crates/agent/src/supervisor/tests/catalog_live.rs` + updated `providers.rs`):** End-to-end `Agents` refresh via wiremock, `ModelCatalogChanged` broadcast, `CostService` price update without restart, live session `CatalogChanged`, subscription OAuth `refresh_provider_models("anthropic")` preserving user `models.json` and picking up new `models.dev` models (`claude-opus-5-6`), external `models.json` edit reloading live.
- **L4 (`ModelCatalog.test.ts` + `model-catalog-events.test.ts`):** UI rendering for live/bundled/error/diff states, Refresh click + toast formatting, capability gating on legacy engines, `ModelCatalogChanged` query invalidation.
- **Integrator verification (`INTEGRATION.md`):** Wire schema regeneration (`just wire-schema-accept && just ts-desktop`), `cargo test` across affected crates, `bun test` / typecheck, and live curl/RPC/file-edit demo on macOS machine 333.

---

## 10. Out of Scope

- Changing `models.dev` into an MCP server or plugin (core model resolution & cost accounting must work offline in the single binary before plugins start).
- Editing `agent.model_catalog.refresh_interval_hours` from the Settings UI (configured via `config.yaml` with a sane 24 h default; can be added as a small follow-up if needed).
- Adding new providers outside `models::ROUTABLE` automatically (unknown upstream providers still need a genai adapter or custom provider entry).
- Replicating `models.dev.json` across mesh peers (each engine fetches independently from `models.dev` or falls back to bundled; machine-scoped like provider listings).

---

## 11. Parallel Lane Breakdown

| Lane | Brief | Owned Files |
|------|-------|-------------|
| **L1** | `docs/tasks/modelcat/L1-models-catalog.md` | `crates/models/src/catalog_live.rs`, `crates/models/src/bin/trim.rs`, `crates/models/tests/live_catalog.rs` |
| **L2** | `docs/tasks/modelcat/L2-agent-fetcher-watcher.md` | `crates/agent/src/catalog_refresh.rs` |
| **L3** | `docs/tasks/modelcat/L3-supervisor-and-tui.md` | `crates/agent/src/supervisor/core/catalog_live.rs`, `crates/agent/src/supervisor/core/providers.rs`, `crates/agent/src/supervisor/tests/catalog_live.rs`, `crates/agent/src/supervisor/tests/providers.rs`, `crates/tui/src/components/models.rs` |
| **L4** | `docs/tasks/modelcat/L4-desktop-ui.md` | `crates/desktop/ui/src/components/settings/ModelCatalog.tsx`, `crates/desktop/ui/src/components/settings/model-catalog.ts`, `crates/desktop/ui/src/components/settings/ModelCatalog.test.ts`, `crates/desktop/ui/src/lib/model-catalog-events.test.ts` |

Shared registration points (`crates/models/src/lib.rs`, `crates/agent/src/lib.rs`, `crates/agent/src/supervisor.rs`, `crates/agent/src/supervisor/providers.rs`, `crates/agent/src/supervisor/startup.rs`, `crates/agent/src/supervisor/tests/mod.rs`, `crates/agent/src/rpc_settings.rs`, `crates/agent/src/rpc_machines.rs`, `crates/chatshare/src/project.rs`, `crates/slack/src/channel.rs`, `crates/tui/src/model/agents.rs`, `crates/tui/src/lib.rs`, `crates/theuth/tests/wire_exposure.txt`, `crates/desktop/ui/src/lib/rpc.ts`, `crates/desktop/ui/src/components/settings/ModelProviders.tsx`, `crates/desktop/ui/src/components/settings/model-catalog-contract.ts`) are owned by the frozen contract and committed before lanes start.
