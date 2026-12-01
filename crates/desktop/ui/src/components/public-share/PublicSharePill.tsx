// Status-bar indicator pill for temporary public shares (desktop Popover + phone compact Sheet).
// Permanent webhook receiver shares (`source === 'receiver'`) are excluded via `store/public-shares`.
// Amber normally; red (danger) with faster breathing dot only in the final 5 minutes.

import { useEffect, useState } from 'react'
import { stopAllShares, stopShare } from '@/components/public-share/actions'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Sheet, SheetContent, SheetTitle } from '@/components/ui/sheet'
import { motionAllowed, useAnimations } from '@/lib/animations'
import { cn } from '@/lib/utils'
import {
  FAST_TICK_WINDOW_MS,
  type PillModel,
  edgePendingLabel,
  machineLabel,
  pillModel,
  pillTimeLeft,
  shareHostPath,
  shareSourceKind,
  usePublicShares,
} from '@/store/public-shares'

const SLOW_TICK_MS = 15_000
const FAST_TICK_MS = 1_000

/** Re-render while a temporary share has a countdown: every 1 s under 10 min, else every 15 s. */
function usePillClock(soonestMs: number | null): number {
  const [now, setNow] = useState(() => Date.now())
  const fast = soonestMs !== null && soonestMs - now <= FAST_TICK_WINDOW_MS + SLOW_TICK_MS
  useEffect(() => {
    if (soonestMs === null) return
    const ms = fast ? FAST_TICK_MS : SLOW_TICK_MS
    const id = window.setInterval(() => {
      if (document.visibilityState === 'hidden') return
      setNow(Date.now())
    }, ms)
    return () => window.clearInterval(id)
  }, [soonestMs, fast])
  return soonestMs === null ? Date.now() : now
}

export function PublicSharePill({ compact = false }: { compact?: boolean }) {
  const shares = usePublicShares((s) => s.shares)
  const traffic = usePublicShares((s) => s.traffic)
  const edgePending = usePublicShares((s) => s.edgePending)
  const machines = usePublicShares((s) => s.machines)
  const animationsOn = useAnimations((s) => s.enabled)

  const initial = pillModel(shares, edgePending, Date.now())
  const now = usePillClock(initial?.soonestMs ?? null)
  const model = pillModel(shares, edgePending, now)

  const [open, setOpen] = useState(false)
  const [stoppingAll, setStoppingAll] = useState(false)
  const [stoppingId, setStoppingId] = useState<string | null>(null)

  useEffect(() => {
    if (!model) setOpen(false)
  }, [model])

  if (!model) return null

  const animate = animationsOn && motionAllowed()
  const danger = model.danger

  const handleStopAll = async () => {
    setStoppingAll(true)
    try {
      await stopAllShares()
    } finally {
      setStoppingAll(false)
    }
  }

  const handleStopOne = async (id: string) => {
    setStoppingId(id)
    try {
      await stopShare(id)
    } finally {
      setStoppingId((cur) => (cur === id ? null : cur))
    }
  }

  const pillColors = danger
    ? 'border-danger/50 bg-danger/20 text-danger'
    : 'border-[color-mix(in_oklab,var(--share-amber)_40%,transparent)] bg-[color-mix(in_oklab,var(--share-amber)_16%,transparent)] text-[var(--share-amber)]'

  const dividerColors = danger
    ? 'border-danger/50'
    : 'border-[color-mix(in_oklab,var(--share-amber)_40%,transparent)]'

  const dotClass = cn(
    'inline-block shrink-0 rounded-full',
    compact ? 'size-[5px]' : 'size-[7px]',
    danger ? 'bg-danger' : 'bg-[var(--share-amber)]',
    animate && (danger ? 'share-pill-breathe-fast' : 'share-pill-breathe'),
  )

  const details = (
    <ShareDetails
      model={model}
      now={now}
      traffic={traffic}
      machines={machines}
      stoppingAll={stoppingAll}
      stoppingId={stoppingId}
      onStopOne={(id) => void handleStopOne(id)}
      onStopAll={() => void handleStopAll()}
    />
  )

  if (compact) {
    return (
      <>
        <button
          type="button"
          data-public-share-pill=""
          data-compact=""
          data-danger={danger || undefined}
          data-edge-pending={model.mode === 'edge_pending' || undefined}
          aria-label={model.label}
          onClick={() => setOpen(true)}
          className={cn(
            'relative inline-flex h-[14px] shrink-0 items-center gap-1 rounded border px-1.5 text-[10px] leading-none font-medium tabular-nums',
            pillColors,
          )}
        >
          {/* Finger-sized tap target without expanding the 14px phone status line. */}
          <span aria-hidden className="absolute -inset-x-2 top-1/2 h-9 -translate-y-1/2" />
          <span aria-hidden className={dotClass} />
          <span className="truncate">{model.compactLabel}</span>
        </button>
        <Sheet open={open} onOpenChange={setOpen}>
          <SheetContent side="bottom" className="max-h-[60vh] gap-0 rounded-t-xl p-4" data-public-share-popover="" onOpenAutoFocus={(e) => e.preventDefault()}>
            <SheetTitle className="sr-only">Public shares</SheetTitle>
            {details}
          </SheetContent>
        </Sheet>
      </>
    )
  }

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <span
        role="status"
        aria-live="polite"
        data-public-share-pill=""
        data-danger={danger || undefined}
        data-edge-pending={model.mode === 'edge_pending' || undefined}
        className={cn('inline-flex h-[16px] shrink-0 items-center rounded border text-[11px] leading-none font-medium tabular-nums', pillColors)}
      >
        <PopoverTrigger asChild>
          <button
            type="button"
            data-public-share-trigger=""
            className="inline-flex h-full items-center gap-1.5 px-1.5 outline-hidden hover:opacity-90 focus-visible:underline"
          >
            <span aria-hidden className={dotClass} />
            <span className="max-w-64 truncate">{model.label}</span>
          </button>
        </PopoverTrigger>
        {model.mode === 'active' && (
          <button
            type="button"
            data-public-share-stop=""
            disabled={stoppingAll}
            onClick={() => void handleStopAll()}
            className={cn('h-full shrink-0 border-l px-1.5 opacity-85 hover:opacity-100 disabled:opacity-50', dividerColors)}
          >
            {stoppingAll ? '…' : 'Stop'}
          </button>
        )}
      </span>
      <PopoverContent
        side="top"
        align="end"
        sideOffset={6}
        data-public-share-popover=""
        className="w-[340px] max-w-[calc(100vw-16px)] rounded-lg border-border bg-card p-3 text-xs text-foreground shadow-lg"
      >
        {details}
      </PopoverContent>
    </Popover>
  )
}

function ShareDetails({
  model,
  now,
  traffic,
  machines,
  stoppingAll,
  stoppingId,
  onStopOne,
  onStopAll,
}: {
  model: PillModel
  now: number
  traffic: ReturnType<typeof usePublicShares.getState>['traffic']
  machines: ReturnType<typeof usePublicShares.getState>['machines']
  stoppingAll: boolean
  stoppingId: string | null
  onStopOne(id: string): void
  onStopAll(): void
}) {
  const danger = model.danger
  return (
    <div className="text-xs text-foreground">
      <div className="mb-1.5 flex items-center gap-1.5 font-semibold">
        <span aria-hidden className={cn('inline-block size-[7px] shrink-0 rounded-full', danger ? 'bg-danger' : 'bg-[var(--share-amber)]')} />
        <span>{model.mode === 'edge_pending' ? 'Stopping public shares' : 'Public on the internet'}</span>
      </div>

      {model.edgePending !== null && (
        <p data-edge-pending-detail="" className="mb-2 text-[11px] text-[var(--share-amber)]">
          {edgePendingLabel(model.edgePending)}
        </p>
      )}

      {model.shares.length > 0 && (
        <div className="divide-y divide-border-subtle">
          {model.shares.map((s) => {
            const left = pillTimeLeft(s.expires_ms, now)
            const t = traffic[s.id]
            const otherMachine = machines && s.engine !== machines.self ? `on ${machineLabel(s.engine, machines)}` : null
            const meta = [
              shareSourceKind(s.source),
              otherMachine,
              left ? `${left} left` : s.state === 'pending' ? 'pending' : null,
              t ? `${t.requests} req` : null,
            ]
              .filter(Boolean)
              .join(' · ')
            return (
              <div key={s.id} data-share-row={s.id} className="flex items-center gap-2 py-1.5">
                <div className="min-w-0 flex-1">
                  <div className="truncate font-mono text-foreground">{shareHostPath(s)}</div>
                  {meta && <div className="truncate text-[11px] text-fg-tertiary tabular-nums">{meta}</div>}
                </div>
                <button
                  type="button"
                  disabled={stoppingId === s.id || stoppingAll}
                  onClick={() => onStopOne(s.id)}
                  className="shrink-0 rounded border border-danger/50 px-2 py-0.5 text-[11px] text-danger hover:bg-danger/10 disabled:opacity-50"
                >
                  {stoppingId === s.id ? 'Stopping…' : 'Stop'}
                </button>
              </div>
            )
          })}
        </div>
      )}

      <div className="mt-2 flex items-center gap-2 border-t border-border-subtle pt-2 text-[11px] text-fg-tertiary">
        <span className="min-w-0 flex-1 truncate">
          {model.mode === 'edge_pending' ? 'Retries automatically on reconnect' : 'Event endpoints are listed under Events'}
        </span>
        <button
          type="button"
          data-popover-stop-all=""
          disabled={stoppingAll}
          onClick={onStopAll}
          className="shrink-0 rounded border border-danger/50 px-2 py-0.5 text-[11px] text-danger hover:bg-danger/10 disabled:opacity-50"
        >
          {stoppingAll ? 'Stopping…' : model.mode === 'edge_pending' ? 'Retry stop' : 'Stop all'}
        </button>
      </div>
    </div>
  )
}
