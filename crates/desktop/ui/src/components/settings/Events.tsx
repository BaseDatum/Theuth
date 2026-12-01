// 231 §5: Settings › Sharing › Events — permanent webhook receiver status, engine-local endpoints
// (approval, enable switch, URL copy, HumanPress secret reveal, counters), and recent event log
// with dry-run and replay.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Copy, Eye, EyeOff, FlaskConical, KeyRound, Play, RefreshCw, RotateCcw } from 'lucide-react'
import { useEffect, useState } from 'react'
import { Dot, Empty, Row, Section, errorText, useAction } from '@/components/settings/shared'
import type { TabProps } from '@/components/settings/types'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Switch } from '@/components/ui/switch'
import { notify } from '@/lib/notify'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import type { ApprovalStatus, EndpointView, EventRecord, Match, ReceiverView, SecretReveal } from '@/rpc/bindings/method.webhooks.output'
import { isReceiverActive, useEventsStatus } from '@/store/events-status'

const LOG_LIMIT = 50

const RECEIVER_STATE_LABEL: Record<string, string> = {
  live: 'live',
  pending: 'waiting for certificate',
  offline: 'offline (reconnecting)',
  stopped: 'Off',
  none: 'not enabled',
}

/** Human label for `ReceiverView.state`. When off and a receiver address is known, reads `Off — <url> is not reachable`. */
export function receiverStateLabel(state: string, url?: string | null, host?: string | null): string {
  if (state === 'stopped' || state === 'none') {
    const addr = url?.trim() || (host?.trim() ? `https://${host.trim()}` : '')
    if (addr) return `Off — ${addr} is not reachable`
  }
  return RECEIVER_STATE_LABEL[state] ?? state
}

/** Amber notice text when the receiver is not live; `null` when live. */
export function receiverWarning(state: string): string | null {
  if (state === 'live') return null
  if (state === 'pending') return 'Receiver is waiting for a TLS certificate. Events will be delivered once it goes live.'
  if (state === 'offline') return 'Receiver is offline and reconnecting. Incoming events cannot be delivered until it is back online.'
  if (state === 'stopped') return 'Receiver is stopped. Turn it on to start receiving webhook events again.'
  return 'Receiver is not enabled yet. Turn it on or approve an endpoint to start receiving webhook events.'
}

/** Full endpoint URL: prefer an absolute `ep.url`, else join `receiverUrl` + `ep.id`, else fall back to `ep.url`. */
export function endpointUrl(ep: Pick<EndpointView, 'id' | 'url'>, receiverUrl?: string | null): string {
  if (ep.url && /^https?:\/\//.test(ep.url)) return ep.url
  const base = receiverUrl?.trim().replace(/\/+$/, '') ?? ''
  if (base && ep.id) return `${base}/${ep.id}`
  return ep.url
}

/** Human-readable approval state label for an endpoint. */
export function approvalLabel(status: ApprovalStatus): string {
  switch (status) {
    case 'approved':
      return 'approved'
    case 'pending':
      return 'pending'
    case 'changed':
      return 'changed since approval'
    case 'invalid':
      return 'invalid'
  }
}

const APPROVAL_CLASS: Record<ApprovalStatus, string> = {
  approved: 'border-success/40 text-success',
  pending: 'border-warning/40 text-warning',
  changed: 'border-warning/40 text-warning',
  invalid: 'border-danger/40 text-danger',
}

/** Compact byte formatter (`0 B`, `512 B`, `1.4 KiB`, `2.3 MiB`). */
export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B'
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GiB`
}

/** Sum of all rejection reason counters on an endpoint. */
export function totalRejected(rejected: Record<string, number>): number {
  let sum = 0
  for (const n of Object.values(rejected)) sum += n
  return sum
}

/** Relative past time for counters (`just now`, `4m ago`, `2h ago`, `3d ago`). */
function ago(ms: number, now = Date.now()): string {
  const s = Math.max(0, Math.floor((now - ms) / 1000))
  if (s < 60) return 'just now'
  if (s < 3600) return `${Math.floor(s / 60)}m ago`
  if (s < 86_400) return `${Math.floor(s / 3600)}h ago`
  return `${Math.floor(s / 86_400)}d ago`
}

function outcomeClass(outcome: string): string {
  if (outcome === 'fired' || outcome === 'would_fire') return 'border-success/40 text-success'
  if (outcome === 'throttled' || outcome === 'debounced' || outcome === 'skipped') return 'border-warning/40 text-warning'
  return 'border-border text-fg-tertiary'
}

function statusClass(status: string): string {
  if (status === 'dispatched') return 'border-success/40 text-success'
  if (status === 'dispatch_error') return 'border-danger/40 text-danger'
  return 'border-border text-fg-secondary'
}

/** Dry-run routines eligible for replay, with `would_fire` first, then `no_match`, then any others. */
export function replayCandidates(matches: readonly Match[]): Match[] {
  const rank = (m: Match) => (m.outcome === 'would_fire' ? 0 : m.outcome === 'no_match' ? 1 : 2)
  return [...matches].sort((a, b) => rank(a) - rank(b) || a.routine.localeCompare(b.routine))
}

async function copyText(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text)
    notify.success(`${label} copied`)
  } catch (e) {
    notify.error(errorText(e))
  }
}

/** 231 §5: Settings › Sharing › Events. */
export function EventsTab(_props: TabProps) {
  const api = useApi()
  const qc = useQueryClient()
  const canReceiver = useQuerySupport(['events_receiver_status'])
  const canList = useQuerySupport(['events_list'])
  const canLog = useQuerySupport(['events_log'])
  const [endpointFilter, setEndpointFilter] = useState('')

  const receiver = useQuery({
    enabled: canReceiver,
    queryKey: queryKeys.eventsReceiver,
    queryFn: () => api.events_receiver_status(),
  })
  const endpoints = useQuery({
    enabled: canList,
    queryKey: queryKeys.eventsEndpoints,
    queryFn: () => api.events_list(),
  })
  const log = useQuery({
    enabled: canLog,
    queryKey: queryKeys.eventsLog(endpointFilter || null),
    queryFn: () => api.events_log(endpointFilter || null, LOG_LIMIT),
  })

  const refreshing = receiver.isFetching || endpoints.isFetching || log.isFetching
  const refreshAll = () => {
    void qc.invalidateQueries({ queryKey: queryKeys.events })
  }

  const endpointNames = [
    ...new Set([
      ...(endpoints.data ?? []).map((e) => e.name),
      ...(log.data ?? []).map((ev) => ev.endpoint),
    ]),
  ].sort()

  if (!canReceiver && !canList && !canLog) {
    return <Empty>Webhook events are not available on this engine.</Empty>
  }

  return (
    <>
      <ReceiverSection receiver={receiver.data} loading={receiver.isPending} error={receiver.error} refreshing={refreshing} onRefresh={refreshAll} />
      <EndpointsSection endpoints={endpoints.data} loading={endpoints.isPending} error={endpoints.error} receiverUrl={receiver.data?.url ?? null} />
      <RecentEventsSection
        events={log.data}
        loading={log.isPending}
        error={log.error}
        endpointFilter={endpointFilter}
        endpointNames={endpointNames}
        onFilterChange={setEndpointFilter}
      />
    </>
  )
}

function ReceiverSection({
  receiver,
  loading,
  error,
  refreshing,
  onRefresh,
}: {
  receiver: ReceiverView | undefined
  loading: boolean
  error: unknown
  refreshing: boolean
  onRefresh: () => void
}) {
  const api = useApi()
  const canDisable = useQuerySupport(['events_receiver_disable'])
  const enable = useAction(() => api.events_receiver_enable(), {
    keys: [queryKeys.events],
    onSuccess: (r) => {
      if (useEventsStatus.getState().loaded) useEventsStatus.getState().setReceiver(r)
      notify.success(r.state === 'live' ? 'Webhook receiver is live' : 'Webhook receiver turned on')
    },
  })
  const disable = useAction(() => api.events_receiver_disable(), {
    keys: [queryKeys.events],
    onSuccess: (r) => {
      if (useEventsStatus.getState().loaded) useEventsStatus.getState().setReceiver(r)
      notify.success('Webhook receiver turned off')
    },
  })

  const state = receiver?.state ?? 'none'
  const live = state === 'live'
  const active = isReceiverActive(receiver)
  const canTurnOn = receiver !== undefined && !active
  const canTurnOff = receiver !== undefined && active && canDisable
  const warning = receiver ? receiverWarning(state) : null
  const baseAddress = receiver?.url || receiver?.host || ''

  return (
    <Section
      title="Receiver"
      actions={
        <Button variant="ghost" size="sm" disabled={refreshing} onClick={onRefresh}>
          <RefreshCw className={refreshing ? 'animate-spin' : undefined} />
          Refresh
        </Button>
      }
    >
      {error != null && <p className="py-2 text-[13px] break-words text-danger">{errorText(error)}</p>}
      {loading && !receiver ? (
        <Empty>Loading receiver status…</Empty>
      ) : receiver ? (
        <>
          <Row
            label="Webhook receiver"
            description={
              <span data-receiver-status="" className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                <span className="inline-flex items-center gap-1.5">
                  <Dot on={live} />
                  {receiverStateLabel(state, receiver.url, receiver.host)}
                </span>
                {receiver.engine && <span>· engine {receiver.engine}</span>}
                {receiver.bytes > 0 && <span>· {formatBytes(receiver.bytes)} accepted</span>}
              </span>
            }
          >
            {canTurnOn && (
              <Button size="sm" disabled={enable.isPending} onClick={() => enable.mutate(undefined)}>
                {enable.isPending ? 'Turning on…' : 'Turn on receiver'}
              </Button>
            )}
            {canTurnOff && (
              <Button variant="destructive" size="sm" disabled={disable.isPending} onClick={() => disable.mutate(undefined)}>
                {disable.isPending ? 'Turning off…' : 'Turn off'}
              </Button>
            )}
          </Row>
          {baseAddress && (
            <Row label="URL base" description={receiver.host && receiver.url ? `Host: ${receiver.host}` : undefined} wide>
              <code data-receiver-url="" className="min-w-0 flex-1 truncate font-mono text-xs text-fg-secondary select-all">
                {baseAddress}
              </code>
              <Button variant="ghost" size="icon-sm" aria-label="Copy receiver URL" onClick={() => void copyText(baseAddress, 'Receiver URL')}>
                <Copy className="size-3.5" />
              </Button>
            </Row>
          )}
          {warning && (
            <div role="status" data-receiver-warning="" className="mt-3 flex items-start gap-2 rounded-lg border border-warning/40 bg-warning/10 px-3 py-2 text-[13px] text-warning">
              <AlertTriangle className="mt-0.5 size-4 shrink-0" />
              <span>{warning}</span>
            </div>
          )}
        </>
      ) : null}
      <p className="pt-3 text-[13px] text-fg-secondary">
        Events are delivered only while this engine is online. Host receivers on an always-on machine.
      </p>
    </Section>
  )
}

function EndpointsSection({
  endpoints,
  loading,
  error,
  receiverUrl,
}: {
  endpoints: EndpointView[] | undefined
  loading: boolean
  error: unknown
  receiverUrl: string | null
}) {
  const api = useApi()
  const approve = useAction((v: { name: string; sha256: string | null }) => api.events_endpoint_approve(v.name, v.sha256), {
    keys: [queryKeys.events],
    onSuccess: (ep) => notify.success(`Approved endpoint ${ep.name}`),
  })
  const setEnabled = useAction((v: { name: string; enabled: boolean }) => api.events_endpoint_set_enabled(v.name, v.enabled), {
    keys: [queryKeys.eventsEndpoints],
  })

  return (
    <Section title="Endpoints">
      {error != null && <p className="py-2 text-[13px] break-words text-danger">{errorText(error)}</p>}
      {loading && !endpoints && <Empty>Loading endpoints…</Empty>}
      {endpoints && endpoints.length === 0 && (
        <Empty>
          No webhook endpoints yet. Ask theuth to create a webhook endpoint in chat, or add a file at{' '}
          <code className="font-mono text-xs">~/.theuth/events/&lt;name&gt;.yaml</code>.
        </Empty>
      )}
      {endpoints?.map((ep) => (
        <EndpointRow
          key={ep.name}
          ep={ep}
          receiverUrl={receiverUrl}
          approving={approve.isPending}
          toggling={setEnabled.isPending}
          onApprove={() => approve.mutate({ name: ep.name, sha256: ep.sha256 || null })}
          onToggle={(enabled) => setEnabled.mutate({ name: ep.name, enabled })}
        />
      ))}
    </Section>
  )
}

function EndpointRow({
  ep,
  receiverUrl,
  approving,
  toggling,
  onApprove,
  onToggle,
}: {
  ep: EndpointView
  receiverUrl: string | null
  approving: boolean
  toggling: boolean
  onApprove: () => void
  onToggle: (enabled: boolean) => void
}) {
  const api = useApi()
  const [revealed, setRevealed] = useState<SecretReveal | null>(null)
  const [showPlain, setShowPlain] = useState(false)
  const reveal = useAction(() => api.events_secret_reveal(ep.name), {
    onSuccess: (res) => {
      setRevealed(res)
      setShowPlain(false)
    },
  })

  useEffect(() => {
    return () => setRevealed(null)
  }, [])

  const url = endpointUrl(ep, receiverUrl)
  const needsApproval = ep.approval === 'pending' || ep.approval === 'changed'
  const rejectedCount = totalRejected(ep.counters.rejected)
  const rejectedTitle =
    rejectedCount > 0
      ? Object.entries(ep.counters.rejected)
          .map(([k, v]) => `${k}: ${v}`)
          .join(', ')
      : undefined

  return (
    <div data-endpoint={ep.name} className="border-b border-border-subtle py-3 last:border-0">
      <div className="flex flex-wrap items-center gap-2">
        <span className="text-sm font-medium break-all">{ep.name}</span>
        {ep.scheme && (
          <Badge variant="secondary" className="font-mono text-[11px] font-normal">
            {ep.scheme}
          </Badge>
        )}
        <Badge variant="outline" className={cn('font-normal', APPROVAL_CLASS[ep.approval])}>
          {approvalLabel(ep.approval)}
        </Badge>
        <div className="ml-auto flex items-center gap-2">
          {needsApproval && (
            <Button size="sm" disabled={approving} onClick={onApprove}>
              Approve
            </Button>
          )}
          <Switch
            checked={ep.enabled}
            disabled={toggling || ep.approval === 'invalid'}
            aria-label={`Enable ${ep.name}`}
            onCheckedChange={onToggle}
          />
        </div>
      </div>

      {ep.note && <p className="mt-1 text-[13px] break-words text-fg-secondary">{ep.note}</p>}
      {ep.error && <p className="mt-1 text-[13px] break-words text-danger">{ep.error}</p>}

      {url && (
        <div className="mt-2 flex items-center gap-1.5">
          <code data-endpoint-url="" className="min-w-0 flex-1 truncate rounded bg-layer-1 px-2 py-1 font-mono text-xs text-fg-secondary select-all">
            {url}
          </code>
          <Button variant="ghost" size="icon-sm" aria-label={`Copy URL for ${ep.name}`} onClick={() => void copyText(url, `URL for ${ep.name}`)}>
            <Copy className="size-3.5" />
          </Button>
        </div>
      )}

      <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-fg-tertiary">
        <span className="tabular-nums">{ep.counters.accepted} accepted</span>
        <span className="tabular-nums" title={rejectedTitle}>
          {rejectedCount} rejected
        </span>
        <span className="tabular-nums">{formatBytes(ep.counters.bytes)}</span>
        <span>
          {ep.counters.last_ms != null ? `last seen ${ago(ep.counters.last_ms)}` : 'never seen'}
        </span>
      </div>

      <div className="mt-2 flex flex-wrap items-center gap-2">
        {!revealed ? (
          <Button variant="outline" size="sm" disabled={reveal.isPending || ep.approval === 'invalid'} onClick={() => reveal.mutate(undefined)}>
            <KeyRound className="size-3.5" />
            {reveal.isPending ? 'Revealing…' : 'Reveal secret'}
          </Button>
        ) : (
          <div data-endpoint-secret={ep.name} className="flex w-full flex-wrap items-center gap-1.5">
            <Input
              readOnly
              type={showPlain ? 'text' : 'password'}
              value={revealed.value}
              aria-label={`Secret for ${ep.name}`}
              className="h-8 min-w-0 flex-1 font-mono text-xs sm:max-w-sm"
            />
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={showPlain ? `Mask secret for ${ep.name}` : `Show secret for ${ep.name}`}
              onClick={() => setShowPlain((v) => !v)}
            >
              {showPlain ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
            </Button>
            <Button variant="outline" size="sm" aria-label={`Copy secret for ${ep.name}`} onClick={() => void copyText(revealed.value, `Secret for ${ep.name}`)}>
              <Copy className="size-3.5" />
              Copy
            </Button>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => {
                setRevealed(null)
                setShowPlain(false)
              }}
            >
              Hide
            </Button>
          </div>
        )}
      </div>
    </div>
  )
}

function RecentEventsSection({
  events,
  loading,
  error,
  endpointFilter,
  endpointNames,
  onFilterChange,
}: {
  events: EventRecord[] | undefined
  loading: boolean
  error: unknown
  endpointFilter: string
  endpointNames: readonly string[]
  onFilterChange: (next: string) => void
}) {
  return (
    <Section
      title="Recent events"
      actions={
        endpointNames.length > 0 && (
          <select
            aria-label="Filter by endpoint"
            value={endpointFilter}
            onChange={(e) => onFilterChange(e.target.value)}
            className="h-8 rounded-md border border-input bg-transparent px-2 text-xs"
          >
            <option value="">All endpoints</option>
            {endpointNames.map((name) => (
              <option key={name} value={name}>
                {name}
              </option>
            ))}
          </select>
        )
      }
    >
      {error != null && <p className="py-2 text-[13px] break-words text-danger">{errorText(error)}</p>}
      {loading && !events && <Empty>Loading recent events…</Empty>}
      {events && events.length === 0 && (
        <Empty>{endpointFilter ? `No recent events for ${endpointFilter}.` : 'No recent webhook events.'}</Empty>
      )}
      {events?.map((ev) => (
        <EventRow key={ev.id} ev={ev} endpointFilter={endpointFilter} />
      ))}
    </Section>
  )
}

function EventRow({ ev, endpointFilter }: { ev: EventRecord; endpointFilter: string }) {
  const api = useApi()
  const [dryRunResult, setDryRunResult] = useState<Match[] | null>(null)
  const [replayOpen, setReplayOpen] = useState(false)
  const [selectedRoutine, setSelectedRoutine] = useState('')
  const [replayResult, setReplayResult] = useState<Match[] | null>(null)

  const dryRun = useAction(() => api.events_dry_run(ev.id, null), {
    onSuccess: (matches) => {
      setDryRunResult(matches)
      const candidates = replayCandidates(matches)
      setSelectedRoutine((prev) => (prev && candidates.some((m) => m.routine === prev) ? prev : (candidates[0]?.routine ?? '')))
    },
  })

  const replay = useAction((routine: string) => api.events_replay(ev.id, routine), {
    keys: [queryKeys.eventsLog(endpointFilter || null)],
    onSuccess: (matches, routine) => {
      setReplayResult(matches)
      const outcome = matches[0]?.outcome ?? 'replayed'
      notify.success(`Replayed to ${routine}: ${outcome}`)
    },
  })

  const openReplay = () => {
    setReplayOpen(true)
    setReplayResult(null)
    if (dryRunResult === null && !dryRun.isPending) {
      dryRun.mutate(undefined)
    } else if (dryRunResult) {
      const candidates = replayCandidates(dryRunResult)
      if (!selectedRoutine && candidates[0]) setSelectedRoutine(candidates[0].routine)
    }
  }

  const candidates = dryRunResult ? replayCandidates(dryRunResult) : []

  return (
    <div data-event={ev.id} className="border-b border-border-subtle py-3 last:border-0">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-sm">
        <span className="text-xs text-fg-tertiary tabular-nums" title={new Date(ev.received_ms).toISOString()}>
          {new Date(ev.received_ms).toLocaleString()}
        </span>
        <Badge variant="secondary" className="font-normal">
          {ev.endpoint}
        </Badge>
        <code className="font-mono text-xs">{ev.event_type || '(no type)'}</code>
        <Badge variant="outline" className={cn('font-normal', statusClass(ev.status))}>
          {ev.status}
        </Badge>
        <span className="ml-auto font-mono text-xs text-fg-tertiary" title={ev.delivery_id}>
          {ev.delivery_id.length > 18 ? `${ev.delivery_id.slice(0, 18)}…` : ev.delivery_id}
        </span>
      </div>

      <div className="mt-1.5 flex flex-wrap items-center gap-1.5 text-xs text-fg-secondary">
        {ev.matched.length === 0 ? (
          <span className="text-fg-tertiary">No routines matched</span>
        ) : (
          ev.matched.map((m) => (
            <Badge key={`${m.routine}-${m.outcome}`} variant="outline" className={cn('font-normal', outcomeClass(m.outcome))} title={m.reason ?? undefined}>
              {m.routine}: {m.outcome}
            </Badge>
          ))
        )}
      </div>

      <div className="mt-2 flex flex-wrap items-center gap-2">
        <Button variant="outline" size="xs" disabled={dryRun.isPending} onClick={() => dryRun.mutate(undefined)}>
          <FlaskConical className="size-3.5" />
          {dryRun.isPending ? 'Running…' : 'Dry run'}
        </Button>
        <Button variant="outline" size="xs" disabled={dryRun.isPending || replay.isPending} onClick={openReplay}>
          <RotateCcw className="size-3.5" />
          Replay to routine…
        </Button>
      </div>

      {dryRunResult !== null && (
        <div data-dry-run={ev.id} className="mt-2 rounded-md border border-border-subtle bg-layer-1 p-2.5 text-xs">
          <div className="mb-1 font-medium text-fg-secondary">Dry run</div>
          {dryRunResult.length === 0 ? (
            <p className="text-fg-tertiary">No routines target this endpoint.</p>
          ) : (
            <ul className="space-y-1">
              {dryRunResult.map((m) => (
                <li key={m.routine} className="flex flex-wrap items-center gap-2">
                  <span className="font-mono">{m.routine}</span>
                  <Badge variant="outline" className={cn('font-normal', outcomeClass(m.outcome))}>
                    {m.outcome}
                  </Badge>
                  {m.reason && <span className="text-fg-tertiary">{m.reason}</span>}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

      {replayOpen && (
        <div data-replay-panel={ev.id} className="mt-2 flex flex-wrap items-center gap-2 rounded-md border border-border-subtle bg-layer-1 p-2.5 text-xs">
          {dryRun.isPending ? (
            <span className="text-fg-tertiary">Finding matching routines…</span>
          ) : candidates.length === 0 ? (
            <span className="text-fg-tertiary">No routines available to replay against this endpoint.</span>
          ) : (
            <>
              <select
                aria-label={`Choose routine for ${ev.id}`}
                value={selectedRoutine}
                onChange={(e) => setSelectedRoutine(e.target.value)}
                className="h-7 rounded-md border border-input bg-transparent px-2 text-xs"
              >
                {candidates.map((m) => (
                  <option key={m.routine} value={m.routine}>
                    {m.routine} ({m.outcome})
                  </option>
                ))}
              </select>
              <Button size="xs" disabled={!selectedRoutine || replay.isPending} onClick={() => replay.mutate(selectedRoutine)}>
                <Play className="size-3" />
                {replay.isPending ? 'Replaying…' : 'Replay'}
              </Button>
            </>
          )}
          <Button variant="ghost" size="xs" onClick={() => setReplayOpen(false)}>
            Cancel
          </Button>
          {replayResult && replayResult.length > 0 && (
            <div className="w-full pt-1 text-fg-secondary">
              {replayResult.map((m) => (
                <span key={m.routine} className="mr-2 inline-flex items-center gap-1">
                  <span className="font-mono">{m.routine}</span>: {m.outcome}
                  {m.reason ? ` (${m.reason})` : ''}
                </span>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  )
}
