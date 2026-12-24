# Lane L4: Desktop/Web/iOS UI — Settings › Models › Providers Catalog Section & Live Invalidation Tests

**Feature:** Live Model Catalog (T-875, design doc `docs/design/256-modelcat-plan.md`)  
**Worker rules:** Do NOT ask questions. Do NOT run `cargo`, `bun install`, `npm install`, or tests. Edit ONLY your owned files.

---

## 1. Goal

Implement the **Model catalog** section in **Settings › Models › Providers** and its formatting/DOM/event tests:

1. Pure formatting helpers in `crates/desktop/ui/src/components/settings/model-catalog.ts`.
2. React component `ModelCatalog` in `crates/desktop/ui/src/components/settings/ModelCatalog.tsx` (already imported and rendered at the top of `ModelProviders.tsx`).
3. Unit & DOM tests in `crates/desktop/ui/src/components/settings/ModelCatalog.test.ts`.
4. Live event invalidation test in `crates/desktop/ui/src/lib/model-catalog-events.test.ts` verifying `ModelCatalogChanged` invalidates `queryKeys.models`, `queryKeys.providers`, `queryKeys.modelCatalog`, and helper model queries.

---

## 2. File Ownership

### OWNED files (create or edit ONLY these)
- `crates/desktop/ui/src/components/settings/model-catalog.ts`
- `crates/desktop/ui/src/components/settings/ModelCatalog.tsx`
- `crates/desktop/ui/src/components/settings/ModelCatalog.test.ts` (new file)
- `crates/desktop/ui/src/lib/model-catalog-events.test.ts` (new file)

### READ-ONLY files (read for context; DO NOT edit)
- `docs/design/256-modelcat-plan.md`
- `crates/desktop/ui/src/components/settings/model-catalog-contract.ts` (frozen TypeScript types & `CATALOG_STRINGS` — import from here!)
- `crates/desktop/ui/src/components/settings/ModelProviders.tsx` (already renders `<ModelCatalog />` above `<ProviderList />`)
- `crates/desktop/ui/src/components/settings/providers.ts` (reference for house formatting/style conventions)
- `crates/desktop/ui/src/components/settings/shared.tsx` (`Section`, `Row`, `Dot`, `useAction`)
- `crates/desktop/ui/src/components/settings/ModelProviders.accounts.test.ts` (reference for vitest DOM test setup using `./test-dom`, `QueryClientProvider`, `createRoot`, `act`)
- `crates/desktop/ui/src/lib/rpc.ts` (already defines `queryKeys.modelCatalog` and invalidates on `ModelCatalogChanged`)

---

## 3. Frozen Contract & Exact Strings

Import types and constants from `@/components/settings/model-catalog-contract`:
- `ModelCatalogStatus`, `ModelCatalogRefreshResult`, `ProviderCatalogDiff`, `CatalogSource`, `CatalogRefreshOutcome`
- `CATALOG_STRINGS`:
  - `sectionTitle`: `'Model catalog'`
  - `rowLabel`: `'models.dev catalog'`
  - `refreshButton`: `'Refresh model catalog'`
  - `refreshingButton`: `'Refreshing…'`
  - `sourceFetched`: `'Live catalog (models.dev)'`
  - `sourceBundled`: `'Bundled catalog (offline fallback)'`
  - `neverFetched`: `'Never fetched'`
  - `autoRefreshOff`: `'Auto-refresh off'`
  - `upToDate`: `'Model catalog is up to date'`

### Exact Formatting Rules (design 256 §5.4)
1. `catalogSourceText(status)`:
   - `const label = status.source === 'fetched' ? CATALOG_STRINGS.sourceFetched : CATALOG_STRINGS.sourceBundled`
   - `const pWord = status.provider_count === 1 ? 'provider' : 'providers'`
   - `const mWord = status.model_count === 1 ? 'model' : 'models'`
   - Return `` `${label} · ${status.provider_count} ${pWord}, ${status.model_count} ${mWord}` ``
2. `catalogFetchedText(fetchedAtMs, nowMs = Date.now())`:
   - If `fetchedAtMs === null`: return `CATALOG_STRINGS.neverFetched` (`'Never fetched'`)
   - Compute `const diffSec = Math.max(0, Math.floor((nowMs - fetchedAtMs) / 1000))`
   - `< 60` → `'Last fetched just now'`
   - `< 3600` → `` `Last fetched ${Math.floor(diffSec / 60)}m ago` ``
   - `< 86400` → `` `Last fetched ${Math.floor(diffSec / 3600)}h ago` ``
   - `>= 86400` → `` `Last fetched ${Math.floor(diffSec / 86400)}d ago` ``
3. `catalogAutoRefreshText(status)`:
   - If `!status.auto_refresh || status.refresh_interval_hours <= 0`: return `CATALOG_STRINGS.autoRefreshOff` (`'Auto-refresh off'`)
   - Return `` `Auto-refresh every ${status.refresh_interval_hours}h` ``
4. `catalogErrorText(error)`:
   - Return `` `Last refresh failed: ${error} (using last good catalog)` ``
5. `catalogDiffLines(diff)`:
   - For each `d` in `diff` where `d.added.length > 0 || d.removed.length > 0`:
     - Build parts:
       - If `d.added.length > 0`: format up to 4 model ids joined by `', '` (append `` `, +${d.added.length - 4} more` `` when `> 4`) → `` `+${d.added.length} (${preview})` ``
       - If `d.removed.length > 0`: format up to 4 model ids joined by `', '` (append `` `, +${d.removed.length - 4} more` `` when `> 4`) → `` `−${d.removed.length} (${preview})` `` (note Unicode minus `−` `\u2212`, matching `providers.ts` line 100!)
     - Return `` `${d.provider}: ${parts.join(', ')}` ``
6. `catalogToastText(result)`:
   - Sum `added = result.diff.reduce((n, d) => n + d.added.length, 0)` and `removed = result.diff.reduce((n, d) => n + d.removed.length, 0)`.
   - If `added === 0 && removed === 0`: return `CATALOG_STRINGS.upToDate` (`'Model catalog is up to date'`).
   - `const providers = result.diff.filter((d) => d.added.length > 0 || d.removed.length > 0).length`
   - `const pWord = providers === 1 ? 'provider' : 'providers'`
   - Return `` `Model catalog updated (+${added}, −${removed} across ${providers} ${pWord})` ``

---

## 4. Step-by-Step Component Implementation (`ModelCatalog.tsx`)

1. Capability & safe-mock gating (CRITICAL so existing `ModelProviders.*.test.ts` suites that mock `useApi: () => ({})` NEVER fail!):
   ```tsx
   const canSupport = useQuerySupport(['model_catalog_status', 'refresh_model_catalog'])
   const api = useApi()
   const hasStatusRpc = typeof (api as { model_catalog_status?: unknown }).model_catalog_status === 'function'
   const hasRefreshRpc = typeof (api as { refresh_model_catalog?: unknown }).refresh_model_catalog === 'function'
   ```
   - `useQuery`:
     ```tsx
     const statusQuery = useQuery({
       enabled: canSupport && hasStatusRpc,
       queryKey: queryKeys.modelCatalog,
       queryFn: () => api.model_catalog_status(),
     })
     ```
   - If `!canSupport` return `null`.
   - If `!hasStatusRpc && !statusQuery.data` return `null` (so tests mocking `useApi: () => ({})` without seeding `queryKeys.modelCatalog` render cleanly without throwing or shifting button queries in `ModelProviders.accounts.test.ts`!).
2. Mutation for the **Refresh model catalog** button:
   ```tsx
   const qc = useQueryClient()
   const [lastResult, setLastResult] = useState<ModelCatalogRefreshResult | null>(null)
   const refresh = useAction(() => api.refresh_model_catalog(), {
     keys: [queryKeys.modelCatalog, queryKeys.providers, queryKeys.models],
     onSuccess: (res) => {
       setLastResult(res)
       qc.setQueryData(queryKeys.modelCatalog, res.status)
       toast.success(catalogToastText(res))
     },
     onError: () => {
       // Refresh status query so the newly persisted `last_error` displays in place.
       void qc.invalidateQueries({ queryKey: queryKeys.modelCatalog })
     },
   })
   ```
   (Check how `useAction` in `@/components/settings/shared` handles `onError` — read `crates/desktop/ui/src/components/settings/shared.tsx` first to make sure `onError` is a supported option or handle it via a `try { ... } catch (err) { void qc.invalidateQueries({ queryKey: queryKeys.modelCatalog }); throw err }` inside the mutation fn!)
3. Rendering:
   - Use `<Section title={CATALOG_STRINGS.sectionTitle}>` and `<Row label={CATALOG_STRINGS.rowLabel} description={...}>`.
   - Button on the right of the `<Row>`:
     ```tsx
     <Button
       size="sm"
       variant="outline"
       disabled={!hasRefreshRpc || busy}
       onClick={() => refresh.mutate()}
     >
       <RefreshCw className={busy ? 'animate-spin' : undefined} />
       {busy ? CATALOG_STRINGS.refreshingButton : CATALOG_STRINGS.refreshButton}
     </Button>
     ```
     where `const busy = refresh.isPending || !!status?.refreshing`.
   - Description inside `<Row>`:
     - Line 1 (when `status` is loaded): `{catalogSourceText(status)}`
     - Line 2 (when `status` is loaded): `{catalogFetchedText(status.fetched_at_ms)} · {catalogAutoRefreshText(status)}`
     - If `status?.last_error`: render `<p role="alert" className="mt-1 text-xs text-destructive">{catalogErrorText(status.last_error)}</p>`
     - If `diffLines.length > 0` (from `lastResult?.diff` if present and non-empty, else `status?.last_diff ?? []`): render a compact `<ul className="mt-1 space-y-0.5 font-mono text-xs text-fg-secondary">` with one `<li>` per line in `diffLines`!
     - If `lastResult && lastResult.diff.length === 0`: render `<p role="status" className="mt-1 text-xs text-fg-tertiary">{CATALOG_STRINGS.upToDate}</p>`.
     - While loading initial status (`!status && !statusQuery.error`): `'Loading catalog status…'`.
     - If initial query failed (`statusQuery.error`): `` `Could not read catalog status: ${statusQuery.error.message}` ``.

---

## 5. Tests to Write

### `crates/desktop/ui/src/components/settings/ModelCatalog.test.ts`
Follow the exact DOM test style of `ModelProviders.accounts.test.ts` (`./test-dom`, `QueryClientProvider`, `createRoot`, `act`):
1. `formats source, fetched time, auto-refresh, error, diff lines, and toast strings`
   - Unit-test all 6 pure functions in `model-catalog.ts` including edge cases: singular/plural counts, `Never fetched`, `just now`, `5m ago`, `3h ago`, `2d ago`, auto-refresh on/off, `>4` added models truncation (`+1 more`), Unicode minus `−`, and up-to-date vs updated toast.
2. `renders live catalog status, error banner, and last diff`
   - Seed `queryKeys.modelCatalog` with `source: 'fetched'`, `last_error: 'HTTP 403 Forbidden'`, `last_diff: [{ provider: 'anthropic', added: ['claude-opus-5-6'], removed: [] }]`.
   - Assert rendered text contains `'Model catalog'`, `'Live catalog (models.dev) · 24 providers, 412 models'`, `'Auto-refresh every 24h'`, `'Last refresh failed: HTTP 403 Forbidden (using last good catalog)'`, and `'anthropic: +1 (claude-opus-5-6)'`.
3. `clicking Refresh model catalog calls refresh_model_catalog, updates status, and displays diff`
   - Mock `api.model_catalog_status` (bundled, never fetched) and `api.refresh_model_catalog` (updated with `claude-opus-5-6`, `claude-sonnet-5-6`).
   - Click button `'Refresh model catalog'`, assert `api.refresh_model_catalog` called once, rendered text updates to `'Live catalog (models.dev)'` and `'anthropic: +2 (claude-opus-5-6, claude-sonnet-5-6)'`.
4. `hides section when engine lacks model_catalog_status capability`
   - Set `useConnection` discovery to a modern engine whose `methods` list omits `model_catalog_status` and `refresh_model_catalog`.
   - Assert `ModelCatalog` renders nothing (`host.textContent === ''`).

### `crates/desktop/ui/src/lib/model-catalog-events.test.ts`
1. `ModelCatalogChanged invalidates models, providers, modelCatalog, and helper model queries`
   - Mount a minimal component calling `useInvalidateOn()` inside `QueryClientProvider`.
   - Spy on `qc.invalidateQueries`.
   - Dispatch `[{ key: 'agent.events@1', event: { type: 'ModelCatalogChanged', generation: 1, source: 'fetched', fetched_at_ms: 1798146000000 } }]` via `dispatch` from `@/store/sessions` (check `crates/desktop/ui/src/store/favorite-models.test.ts` for exact `dispatch` signature!).
   - Assert `invalidateQueries` was called for `queryKeys.models`, `queryKeys.providers`, `queryKeys.modelCatalog`, and `queryKeys.titleModel`.

---

## 6. Acceptance Criteria

- [ ] No `throw new Error('L4: ...')` or stub `return null` remains.
- [ ] All user-facing strings match `CATALOG_STRINGS` and design 256 §5.4 verbatim.
- [ ] Safe when `useApi()` is mocked as `{}` (existing `ModelProviders.*.test.ts` tests unaffected).
- [ ] `ModelCatalog.test.ts` and `model-catalog-events.test.ts` are complete and follow existing vitest conventions.
- [ ] Only owned files were created/modified.
