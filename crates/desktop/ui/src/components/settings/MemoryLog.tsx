import { useQueryClient } from '@tanstack/react-query'
import { LoaderCircle } from 'lucide-react'
import { copyField, fromGetter } from '@/components/settings/copy/fields'
import { LedgerSection, type SharedMemoryProps, TailSection } from '@/components/settings/MemoryShared'
import { Count, Row, Section, useAction } from '@/components/settings/shared'
import { Button } from '@/components/ui/button'
import { Switch } from '@/components/ui/switch'
import { ago } from '@/lib/costs/format'
import { fmtBytes } from '@/lib/files'
import {
  LOG_DEFAULTS,
  LOG_RANGES,
  type LogConfig,
  logIndexDelete,
  logIndexRebuild,
  logIndexStateLabel,
  logQueryKeys,
  logSettingsSet,
  useLogIndexStatus,
  useLogSettings,
} from '@/lib/logIndex'
import { useApi } from '@/lib/rpc'

type LogNumericKey = Exclude<keyof LogConfig, 'index' | 'trigram'>
type LogFieldRow = readonly [LogNumericKey, string, string, string, number, number]

// Functions, not consts: they read `LOG_RANGES`, an imported const, so they run at render, not at module init (release chunk order).
export const logMarkerFields = (): readonly LogFieldRow[] => [
  ['marker_turns', 'Turns per marker', 'Turns per marker', 'Trimmed turns grouped into each deterministic marker line. 1–64, default 8.', ...LOG_RANGES.marker_turns],
  ['marker_bytes', 'Marker size limit', 'Marker size limit (bytes)', 'Maximum size of one marker line, in bytes. 120–1000, default 300.', ...LOG_RANGES.marker_bytes],
  ['view_bytes', 'Marker view budget', 'Marker view budget (bytes)', 'Marker view size before older markers are coarsened, in bytes. 4000–64000, default 16000.', ...LOG_RANGES.view_bytes],
]

export const logSearchFields = (): readonly LogFieldRow[] => [
  ['prefetch_bytes', 'Log prefetch size', 'Log prefetch size (bytes)', "Top log search snippets added to each turn's input, in bytes; 0 turns it off. 0–8000, default 2000.", ...LOG_RANGES.prefetch_bytes],
  ['query_ms', 'Query time limit', 'Query time limit (ms)', 'Maximum runtime for a read-only log_query call, in milliseconds. 200–10000, default 2000.', ...LOG_RANGES.query_ms],
  ['query_rows', 'Query row cap', 'Query row cap', 'Maximum rows returned by a log_query call. 10–2000, default 200.', ...LOG_RANGES.query_rows],
  ['query_bytes', 'Query result cap', 'Query result cap (bytes)', 'Maximum size of any one log tool result, in bytes. 2000–64000, default 16000.', ...LOG_RANGES.query_bytes],
  ['index_cap_chars', 'Indexed text cap', 'Indexed text cap (chars)', 'Per-part character ceiling stored in the index; log_read still returns the full message. 4096–1048576, default 65536.', ...LOG_RANGES.index_cap_chars],
]

export const logFields = (): readonly LogFieldRow[] => [...logMarkerFields(), ...logSearchFields()]

/** Settings › Context › Log sub-tab: Index, Markers, Search, plus shared Tail and Ledger. */
export function MemoryLog({ s, busy: endlessBusy, savePending, saveError, patch: patchEndless, models, info }: SharedMemoryProps) {
  const api = useApi()
  const qc = useQueryClient()
  const logSettings = useLogSettings()
  const logStatus = useLogIndexStatus()
  const saveLog = useAction((next: LogConfig) => logSettingsSet(api, next), {
    keys: [logQueryKeys.settings, logQueryKeys.status],
    onSuccess: (next) => {
      qc.setQueryData(logQueryKeys.settings, next)
    },
  })
  const rebuild = useAction(() => logIndexRebuild(api), {
    keys: [logQueryKeys.status],
    onSuccess: (next) => {
      qc.setQueryData(logQueryKeys.status, next)
    },
  })
  const remove = useAction(() => logIndexDelete(api), {
    keys: [logQueryKeys.status],
    onSuccess: (next) => {
      qc.setQueryData(logQueryKeys.status, next)
    },
  })
  const cfg = logSettings.data
  const st = logStatus.data
  const busy = !cfg || saveLog.isPending
  const indexing = st?.state === 'building' || st?.state === 'rebuilding'
  const patch = (p: Partial<LogConfig>) => cfg && saveLog.mutate({ ...cfg, ...p })
  const lastOpt = st?.last_optimize ? ago(Date.parse(st.last_optimize), Date.now()) : 'never'

  const renderField = ([key, label, ariaLabel, help, min, max]: LogFieldRow) => (
    <Row key={key} label={label} description={help}>
      <Count
        aria-label={ariaLabel}
        value={cfg?.[key]}
        placeholder={cfg ? LOG_DEFAULTS[key] : undefined}
        min={min}
        max={max}
        disabled={busy}
        action={{ mutate: (n) => patch({ [key]: n }), isPending: saveLog.isPending }}
      />
    </Row>
  )

  return (
    <>
      <p className="mb-6 text-[13px] text-fg-secondary">Older turns stay verbatim in a searchable log; the model searches it with log_* tools.</p>
      <Section
        title="Index"
        copy={
          cfg
            ? copyField({
                id: 'log',
                label: 'Log mode settings',
                value: cfg,
                format: (v) => `log index ${v.index ? 'on' : 'off'}, trigram ${v.trigram ? 'on' : 'off'}`,
                plan: (v) => ({ kind: 'calls', calls: [{ method: 'log_settings_set', args: [v] }] }),
                read: fromGetter('log_settings_get', (raw) => raw as LogConfig),
              })
            : undefined
        }
      >
        <Row
          wide
          label="Index status"
          description={
            logStatus.isError
              ? `Could not read index status: ${logStatus.error.message}`
              : st
                ? `${logIndexStateLabel(st)} · ${st.rows.toLocaleString('en-US')} rows · ${st.sessions.toLocaleString('en-US')} sessions · ${fmtBytes(st.bytes)} · last optimise ${lastOpt}`
                : 'Local derived index over raw message history (log.sqlite).'
          }
        >
          <div className="flex w-full flex-col gap-2">
            {st && indexing && (
              <div role="progressbar" aria-label="Log index progress" aria-valuemin={0} aria-valuemax={100} aria-valuenow={st.percent} className="h-1.5 w-full overflow-hidden rounded-full bg-muted">
                <div className="h-full rounded-full bg-primary transition-[width] motion-safe:duration-500" style={{ width: `${st.percent}%` }} />
              </div>
            )}
            {st?.error && (
              <p role="alert" className="text-xs text-danger">
                {st.error}
              </p>
            )}
            {st?.path && <p className="truncate font-mono text-xs text-fg-tertiary">{st.path}</p>}
            <div className="flex flex-wrap items-center gap-2">
              <Button
                size="sm"
                variant="outline"
                disabled={rebuild.isPending || remove.isPending || indexing || !st}
                onClick={() => rebuild.mutate(undefined)}
              >
                {rebuild.isPending && <LoaderCircle className="size-3.5 animate-spin" />}
                Rebuild index (≈1 min)
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={remove.isPending || rebuild.isPending || !st || st.state === 'off'}
                onClick={() => remove.mutate(undefined)}
              >
                {remove.isPending && <LoaderCircle className="size-3.5 animate-spin" />}
                Delete index file
              </Button>
            </div>
          </div>
        </Row>
        <Row label="Build log index" description="Build and keep the local searchable index across every session so log mode can search all history. When off, log mode cannot be selected. Default on.">
          <Switch aria-label="Build log index" checked={cfg?.index ?? LOG_DEFAULTS.index} disabled={busy} onCheckedChange={(v) => patch({ index: v })} />
        </Row>
        <Row label="Trigram substring index" description="Keep a trigram index for fast substring search over code, paths and identifiers. When off, substring search scans. Default on.">
          <Switch aria-label="Trigram substring index" checked={cfg?.trigram ?? LOG_DEFAULTS.trigram} disabled={busy || !(cfg?.index ?? LOG_DEFAULTS.index)} onCheckedChange={(v) => patch({ trigram: v })} />
        </Row>
      </Section>
      <Section title="Markers">{logMarkerFields().map(renderField)}</Section>
      <Section title="Search">{logSearchFields().map(renderField)}</Section>
      <TailSection s={s} busy={endlessBusy} savePending={savePending} saveError={saveError} patch={patchEndless} models={models} info={info} sharedWith="Fractal" />
      <LedgerSection s={s} busy={endlessBusy} savePending={savePending} patch={patchEndless} sharedWith="Fractal" showSuggestions={false} />
    </>
  )
}
