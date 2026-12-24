# Integration & Verification Guide: Live Model Catalog (T-875)

**Feature:** Live `models.dev` runtime fetch, 3-layer merge, live reload, subscription refresh fix, and Settings › Models › Providers UI (`docs/design/256-modelcat-plan.md`).  
**Target host:** macOS machine 333 (after all 4 lanes L1–L4 have landed on the integration branch).

---

## 1. Pre-flight Merge Checklist

Before compiling, confirm every lane touched ONLY its owned files and no `todo!()` / stub throws remain:

```bash
git status
rg -n 'todo!\("L[1-4]|throw new Error\(.L4:' crates/
```

Expected: zero matches.

---

## 2. Regenerate Wire Schema & TypeScript Bindings

Because `plan-modelcat` adds two RPC methods (`model_catalog_status`, `refresh_model_catalog`) and one event variant (`AgentEvent::ModelCatalogChanged` on `agent.events@1`), regenerate the committed OpenRPC / methods fixtures and the desktop UI TypeScript bindings FIRST:

```bash
# On machine 333 (ensure rustc/cargo and bun are on PATH):
just wire-schema-accept
just ts-desktop
```

Inspect the diff on `crates/theuth/tests/fixtures/wire/openrpc-v1.json` and `methods.json`:
- `methods.json` must include `"model_catalog_status"` and `"refresh_model_catalog"`.
- `openrpc-v1.json` must include `ModelCatalogStatus`, `ModelCatalogRefreshResult`, `ProviderCatalogDiff`, `CatalogSource`, `CatalogRefreshOutcome`, and `ModelCatalogChanged` under `agent.events`.
- `crates/theuth/tests/wire_exposure.txt` already includes `agent.events#ModelCatalogChanged public`.

> **Check `rpc-compose` golden wire parity:** If `crates/rpc-compose/tests/it/wire_parity_inc4.rs` or `crates/theuth/tests/wire_exposure.rs` flags any new event variant/fixture check, add a `ModelCatalogChanged` sample to `crates/rpc-compose/tests/fixtures/wire/agent.events.json` and assert `expected.always_wanted = true` in `wire_parity_inc4.rs` (matching `PauseAllChanged`).

---

## 3. Build & Automated Test Commands

Run Rust unit & integration tests across all affected crates:

```bash
cargo test -p models
cargo test -p models --bin trim
cargo test -p agent --lib catalog_refresh
cargo test -p agent --lib supervisor::tests::catalog_live
cargo test -p agent --lib supervisor::tests::providers
cargo test -p tui --lib components::models
cargo test -p chatshare --no-run
cargo test -p slack --no-run
cargo test -p theuth --test wire_exposure --test wire_schema_snapshot
cargo test -p rpc-compose --test wire_parity_inc4
```

Run Desktop UI typecheck and Vitest suites:

```bash
cd crates/desktop/ui
bun run typecheck
bunx vitest run \
  src/components/settings/ModelCatalog.test.ts \
  src/components/settings/ModelProviders.accounts.test.ts \
  src/components/settings/ModelProviders.sync.test.ts \
  src/components/settings/ModelProviders.login.test.ts \
  src/components/settings/providers.test.ts \
  src/lib/model-catalog-events.test.ts
```

Optional full workspace check (including iOS cfg sanity if iOS target is installed):

```bash
cargo check --workspace --tests
```

---

## 4. Live End-to-End Demonstration (macOS Machine 333)

Run against an isolated temporary data dir so your real `~/.theuth` is untouched:

```bash
export DEMO_DIR=$(mktemp -d /tmp/theuth-modelcat-demo.XXXXXX)
cargo build -p theuth
```

### Demo A: Real `models.dev` fetch, ETag `304`, and live catalog reload
1. Start the engine in the background against `$DEMO_DIR`:
   ```bash
   ./target/debug/t --data-dir "$DEMO_DIR" daemon &
   ENGINE_PID=$!
   ```
   (Wait 2 seconds for the RPC socket/port to come up; check `$DEMO_DIR/logs/`.)
2. Check initial status (offline/bundled before first refresh):
   - Call `model_catalog_status` over RPC (or open Desktop UI pointed at `$DEMO_DIR` → **Settings › Models › Providers**).
   - Expected initial status:
     - `source`: `"bundled"`
     - `fetched_at_ms`: `null`
     - `last_error`: `null`
     - `auto_refresh`: `true`, `refresh_interval_hours`: `24`
3. Trigger manual refresh (`refresh_model_catalog` RPC or click **Refresh model catalog** button in Settings › Models › Providers):
   - Expected real output:
     - HTTP `200 OK` from `https://models.dev/api.json` with `User-Agent: theuth/<version> (+https://github.com/BaseDatum/Theuth)` (NO 403!).
     - `$DEMO_DIR/models.dev.json` created (non-empty trimmed JSON, ~200–400 KB) and `$DEMO_DIR/models.dev.meta.json` created with `fetched_at_ms` and `etag`.
     - `status.source == "fetched"`.
     - Settings UI shows `Live catalog (models.dev) · N providers, M models`, `Last fetched just now · Auto-refresh every 24h`, and any per-provider diff lines (or `Model catalog is up to date`).
4. Click **Refresh model catalog** a second time immediately:
   - Expected: conditional GET with `If-None-Match` returns `304 Not Modified` (`outcome: "not_modified"`, toast `Model catalog is up to date`), `$DEMO_DIR/models.dev.json` mtime unchanged!

### Demo B: Live file reload without restart (user `models.json` edit)
1. While the engine and UI (or a running chat session's model picker) stay open, edit `$DEMO_DIR/models.json`:
   ```bash
   cat > "$DEMO_DIR/models.json" <<'EOF'
   {
     "anthropic": {
       "models": {
         "claude-demo-live-99": {
           "id": "claude-demo-live-99",
           "name": "Claude Demo Live 99",
           "limit": { "context": 500000, "output": 32000 },
           "cost": { "input": 3.0, "output": 15.0 }
         }
       }
     }
   }
   EOF
   ```
2. Wait ≤ 3 seconds (2 s stat poll + 250 ms debounce).
3. Expected:
   - Engine logs `"reloading model catalog after disk change"` and broadcasts `AgentEvent::ModelCatalogChanged`.
   - `list_models` and every open chat's model picker immediately show `anthropic/claude-demo-live-99` with **no restart**!

### Demo C: Subscription (OAuth) login `/provider refresh anthropic` preserves user `models.json`
1. Without setting any Anthropic API key, invoke `refresh_provider_models("anthropic")` (or `/provider refresh anthropic` in chat):
   - Expected: succeeds (or returns `no change` if `models.dev` already up to date), AND `anthropic/claude-demo-live-99` in `$DEMO_DIR/models.json` is **still present** (NOT wiped by `reset_provider_models`!).

### Demo D: Failure mode keeps last good catalog
1. Configure `agent.model_catalog.url: "http://127.0.0.1:1/unreachable"` in `$DEMO_DIR/config.yaml` (or disconnect network / point at a 403 mock) and trigger `refresh_model_catalog`:
   - Expected: returns error, `model_catalog_status` shows `last_error` populated AND `source: "fetched"` with full `model_count > 0` (last good catalog preserved!).
   - Settings UI shows `Last refresh failed: ... (using last good catalog)`.

2. Clean up:
   ```bash
   kill "$ENGINE_PID"
   rm -rf "$DEMO_DIR"
   ```

---

## 5. Known Risks & Things to Watch During Integration

1. **Wire fixtures & TS bindings (`just wire-schema-accept && just ts-desktop`):**
   - `ModelCatalog.tsx` calls `api.model_catalog_status()` and `api.refresh_model_catalog()`, and `crates/desktop/ui/src/lib/rpc.ts` listens to `on("agent.events@1", 'ModelCatalogChanged', ...)`. TypeScript typecheck WILL fail until `just wire-schema-accept && just ts-desktop` regenerates `crates/desktop/ui/src/rpc/bindings/`.
2. **`wire_exposure` / `wire_parity_inc4` golden fixtures:**
   - `crates/theuth/tests/wire_exposure.txt` is already updated with `agent.events#ModelCatalogChanged public`. Check whether `wire_exposure` asserts alphabetical sorting or extra fields (`policy.always_wanted = true`).
3. **Existing `ModelProviders.*.test.ts` suites:**
   - Several existing UI tests mock `useApi: () => ({})` without `model_catalog_status`. L4 guards against missing methods on `api`, but verify all 4 existing `ModelProviders` / `providers` test files pass untouched.
4. **Live `models.dev` upstream format changes or Cloudflare User-Agent policy:**
   - Run Demo A against real `https://models.dev/api.json` on machine 333 to verify the live `User-Agent` (`theuth/<version> (+https://github.com/BaseDatum/Theuth)`) returns `200 OK` (not `403`). If Cloudflare ever blocks that UA, `CatalogRefreshCoordinator::user_agent()` is the single place to adjust it.
5. **TUI `Models` component live picker update:**
   - Double-check in `crates/tui/src/components/models.rs` that receiving `Msg::Models(items)` when `self.menu` is already open updates `menu.items` in place and clamps `menu.cursor` cleanly without dropping the user's current `menu.filter` or `menu.provider`.
6. **iOS compile check:**
   - `crates/models/src/catalog_live.rs` and `crates/agent/src/catalog_refresh.rs` have no `#[cfg(not(target_os = "ios"))]` gates and use only iOS-compatible deps (`platform`, `reqwest`, `tokio`). Still verify no accidental desktop-only imports crept in during lane implementation.

---

## Integration result (2026-12-24)

Integrator: omp Opus 5.5, worktree `theuth-integ-1224`, on top of bd/main a5f7c0e0e (orgtag), machine 333.
Merged `plan-modelcat`, then `modelcat-l1` 1413dd50c, `-l2` 2fc5d79bb, `-l3` 09e40b68d, `-l4` 87283ff20 (clean merges, no `todo!()` left).

### Integration changes

- **Design number**: `255-modelcat-plan.md` became `docs/design/256-modelcat-plan.md` (255 = orgtag). Every `design 255` / `255 Dn` /
  `255 §n` reference in the modelcat files now says 256.
- **User-Agent**: `theuth/<version> (+https://github.com/BaseDatum/Theuth)` (the lanes used the old `skymoore/theuth` URL).
- **Compile fix**: `ModelCatalogStatus` and `ModelCatalogRefreshResult` derive `kameo::Reply`; without it `agent` does not build.
- **`RefreshAllModels` dedupe** (L3's note): the keyless login rows (anthropic/openai/xai with no key, not Cursor or Codex) now share
  ONE `models.dev` fetch through `RefreshLoginProvidersFromCatalog` → `refresh_login_providers_from_catalog`. Each row's diff is
  taken against the same pre-fetch catalog. `refresh_login_provider_from_catalog(name)` is the one-row case of the same function. New test
  `supervisor::tests::catalog_live::several_login_rows_refresh_from_one_models_dev_fetch` (wiremock counts exactly one request).
- `crates/models/tests/live_catalog.rs` gained a crate doc (`missing_docs` under clippy `-D warnings`). The stale "FROZEN CONTRACT"
  module notes are gone.
- In the runbook, `wire_parity_inc4` is a module of the `it` target (`cargo test -p rpc-compose --test it wire_parity_inc4`), and the UI
  script is `bun run check`, not `typecheck`.

### Checks

| Check | Result |
|---|---|
| `cargo test -p models` (lib + `live_catalog` + doc) | 31 + 7 + 1 passed |
| `cargo test -p agent --lib catalog_refresh` | 9 passed |
| `cargo test -p agent --lib supervisor::tests::catalog_live` | 5 passed (4 lane tests + the dedupe test) |
| `cargo test -p agent --lib supervisor::tests::providers` | 23 passed |
| `cargo test -p agent --lib` (whole crate) | 2113 passed, 2 failed in the full run; `every_allowlisted_method_is_on_the_wire` then passed once the fixture was accepted (so 2114 / 1). The remaining failure is `acp_child::tests::agy_acp_reuses_live_session_for_usage_only_when_advertised`, which predates this work (its fixture reset time `2026-12-21T10:34:23Z` is now in the past; modelcat does not touch `acp_child`) |
| `cargo test -p tui` / `-p chatshare` / `-p slack` | 299 / 76 / 188 passed (L3 added no TUI tests, so the runbook filter `components::models` matches 0) |
| `just wire-schema-accept` | `methods.json` +`model_catalog_status`, +`refresh_model_catalog`; `openrpc-v1.json` +545 lines, all additions: the two methods, `ModelCatalogStatus`, `ModelCatalogRefreshResult`, `ProviderCatalogDiff`, `CatalogSource`, `CatalogRefreshOutcome`, `agent.events#ModelCatalogChanged` |
| `cargo test -p theuth --test wire_exposure --test wire_schema_snapshot` | 4 + 1 passed (stripped test binaries, see below) |
| `cargo test -p rpc-compose --test it wire_parity_inc4` | 1 passed |
| `cargo test -p agent --lib rpc_machines` | 18 passed (it fails until the fixture is accepted) |
| `cargo clippy -p agent -p models -p tui -p chatshare -p slack --tests --no-deps -- -D warnings` | clean |
| `just ts-desktop` + `bun run check` | 0 errors |
| vitest: the 6 runbook files | 39 passed |
| vitest: the whole desktop UI | 963 files, 7762 passed |

On macOS arm64, the debug `t` and its `theuth` integration test binaries are over 2 GiB and abort in dyld ("map cache into shared region
failed", the issue `scripts/wire-schema.sh` documents). They were run from a `strip`ped, ad-hoc-signed copy.

### Live demonstration (isolated engine, `--data-dir /tmp/theuth-modelcat-demo.*`, RPC 127.0.0.1:47641, every `THEUTH_*` env var unset)

**Demo A: real `https://models.dev/api.json`**
- `model_catalog_status` at first boot: `source: bundled, fetched_at_ms: null, last_error: null, auto_refresh: true, refresh_interval_hours: 24`, 24 providers / 1468 models.
- `refresh_model_catalog` #1: `outcome: updated`, 20 providers changed (+212 / −142 models; anthropic +`claude-opus-5-6`, +`claude-sonnet-5-6`),
  `source: fetched`, `etag: W/"d531bd36…"`, 1538 models. `models.dev.json` is 1,004,713 bytes (trimmed) and `models.dev.meta.json` was written.
- `refresh_model_catalog` #2, 2 s later: `outcome: not_modified`, empty diff, and `models.dev.json` mtime/size unchanged (`1798152300 1004713`).
- The same UA from curl: `HTTP/2 200` with `etag: "d531bd36e6db382558863df33ff5f7b5"`, and `If-None-Match` gets `HTTP 304`. No 403.

**Demo B: `models.json` edit, live reload**
- Writing the runbook's `claude-demo-live-99` block logged "reloading model catalog after disk change" about 1 s later. `provider_models("anthropic")` then
  listed `claude-demo-live-99` (500000 / 32000) with no restart.
- With a WebSocket `subscribe_events` client attached, a second edit (+`claude-demo-live-100`) produced
  `{"type":"ModelCatalogChanged","generation":3,"source":"fetched",…}` about 1.7 s after the write.
- `list_models` itself is empty in this demo engine because no provider is configured, so the catalog was checked with `provider_models`.

**Demo C: keyless `refresh_provider_models("anthropic")`**: `added: [], removed: []` (the catalog was already current via 304), and
`claude-demo-live-99` is still in `models.json` and in the catalog.

**Dedupe**: with `agent.model_catalog.url` pointed at a local `http.server` that serves the real api.json, `refresh_all_models` returned
`opencode-go +8, openai, anthropic, cursor, xai` and the server logged exactly ONE `GET /api.json` for the three keyless login rows.

**Demo D: failure keeps the last good catalog**: with that URL unreachable, `refresh_model_catalog` returned
`-32000 models.dev fetch failed: error sending request for url (http://127.0.0.1:47651/api.json)`. Status afterwards:
`source: fetched, model_count: 1548, last_error: <same message>`.

**UI** (Vite dev + headless Chromium, Settings › Models › Providers): "Live catalog (models.dev) · 24 providers, 1548 models",
"Last fetched just now · Auto-refresh every 24h", the previous run's "Last refresh failed: … (using last good catalog)", and the per-provider
diff lines. Clicking **Refresh model catalog** made a real 304, showed the toast "Model catalog is up to date", and cleared the error line.
