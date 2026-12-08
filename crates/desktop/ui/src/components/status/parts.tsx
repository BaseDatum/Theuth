import { LoaderCircle } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { LOCAL, LOCAL_NAME, useEngines } from '@/link/engines'
import { useOutbox } from '@/lib/outbox'
import { cn } from '@/lib/utils'
import type { ConnState } from '@/rpc/client'
import { useApprovals, useAsks, useSecretRequests } from '@/store/approvals'
import { useConnection } from '@/store/connection'
import { rate, useEventRate } from '@/store/event-rate'
import { type Notice, useNotices } from '@/store/notices'
import { DOT_BG, type Dot, KIND_TAG, dotOf, liveState } from './model'

/** §5: approvals, asks and secret requests waiting on the active engine. */
export function useNeedsYou(): number {
  const approvals = useApprovals((s) => s.pending.length)
  const asks = useAsks((s) => s.pending.length)
  const secrets = useSecretRequests((s) => s.pending.length)
  return approvals + asks + secrets
}

export type EngineStatus = {
  name: string
  /** What the bar shows: the client's state, overruled by `liveState` when frames are still arriving. */
  state: ConnState
  retryAt: number | null
  attempt: number
  retryNow(): void
  buckets: number[]
  rate: number
  needsYou: number
  dot: Dot
}

/**
 * The active engine as the bar shows it. Link engines dial through the same `RpcClient` backoff, so one source.
 * `state` is live (§4): read at render against the client's last inbound frame; `useStatusClock` re-renders every
 * second while the client is not `open`, so the evidence ageing out (or arriving) shows within a second.
 */
export function useEngineStatus(): EngineStatus {
  const active = useEngines((s) => s.active)
  const listed = useEngines((s) => s.engines.find((h) => h.id === s.active)?.name)
  const info = useConnection((s) => s.info?.name)
  const raw = useConnection((s) => s.state)
  const client = useConnection((s) => s.client)
  const retryAt = useConnection((s) => s.retryAt)
  const attempt = useConnection((s) => s.attempt)
  const retryNow = useConnection((s) => s.retryNow)
  const buckets = useEventRate((s) => s.buckets)
  const needsYou = useNeedsYou()
  const r = rate(buckets)
  const name = info ?? listed ?? (active === LOCAL ? LOCAL_NAME : 'Node')
  const state = liveState(raw, client?.lastRx ?? Number.NEGATIVE_INFINITY, Date.now())
  return { name, state, retryAt, attempt, retryNow, buckets, rate: r, needsYou, dot: dotOf(state, needsYou, r) }
}

/**
 * The bar's one clock: closes the event-rate second, expires the slot's notice and re-renders, once a second. Store
 * changes re-render their own readers; the forced render is only for what reads `Date.now()` at render: the reconnect
 * countdown and the live state (§4) while the client is not `open`. So an idle, connected bar does not repaint every
 * second. A hidden window skips the tick: the next visible one catches up (`roll` closes the silent seconds).
 * `engine`: false for the guest bar, which has no connection.
 */
export function useStatusClock(engine = true): void {
  const [, setTick] = useState(0)
  const retryAt = useConnection((s) => s.retryAt)
  const state = useConnection((s) => s.state)
  const counting = useRef(false)
  counting.current = engine && (retryAt !== null || state !== 'open')
  useEffect(() => {
    const id = window.setInterval(() => {
      if (document.visibilityState === 'hidden') return
      const t = Date.now()
      if (engine) useEventRate.getState().roll(t)
      useNotices.getState().expire(t)
      if (counting.current) setTick((n) => n + 1)
    }, 1_000)
    return () => clearInterval(id)
  }, [engine])
  // A notice's lifetime ends on time, not on the next whole-second tick.
  const expiresAt = useNotices((s) => s.current?.expiresAt ?? null)
  useEffect(() => {
    if (expiresAt === null) return
    const id = window.setTimeout(() => useNotices.getState().expire(), Math.max(0, expiresAt - Date.now()))
    return () => clearTimeout(id)
  }, [expiresAt])
}

/** The slot's notice, held a moment after it leaves so it can fade. */
export function useShownNotice(): { notice: Notice | null; leaving: boolean } {
  const current = useNotices((s) => s.current)
  const [held, setHeld] = useState<Notice | null>(current)
  useEffect(() => {
    if (current) {
      setHeld(current)
      return
    }
    const id = window.setTimeout(() => setHeld(null), 200)
    return () => clearTimeout(id)
  }, [current])
  return { notice: current ?? held, leaving: !current && held !== null }
}

export function StatusDot({ dot, small = false }: { dot: Dot; small?: boolean }) {
  return (
    <span
      aria-hidden
      data-tone={dot.tone}
      data-pulse={dot.pulse || undefined}
      className={cn('status-dot inline-block aspect-square shrink-0 rounded-full', small ? 'size-[5px]' : 'size-[7px]', DOT_BG[dot.tone])}
    />
  )
}

/** Writes waiting for the connection (`lib/outbox`); nothing when none wait. */
export function QueuedChip() {
  const n = useOutbox((s) => s.held.length)
  if (n === 0) return null
  return (
    <span data-queued className="shrink-0 text-fg-secondary">
      <span className="font-mono">{n}</span> queued
    </span>
  )
}

export function KindTag({ kind }: { kind: Notice['kind'] }) {
  const tag = KIND_TAG[kind]
  return (
    <span className={cn('inline-flex h-[14px] shrink-0 items-center gap-0.5 rounded-full px-1.5 text-[10px] leading-none font-medium', tag.className)}>
      {kind === 'progress' && <LoaderCircle aria-hidden className="size-2.5 animate-spin motion-reduce:animate-none" />}
      {tag.label}
    </span>
  )
}

/** Runs an action and settles its notice: acting on a sticky notice dismisses it. */
export function act(notice: Notice, a: NonNullable<Notice['action']>): void {
  a.onClick()
  useNotices.getState().dismiss(notice.id)
}

/** The × on a sticky notice: its `cancel` runs (an offer's "Not now" records the answer), then it is dismissed. */
export function closeNotice(notice: Notice): void {
  notice.cancel?.onClick()
  useNotices.getState().dismiss(notice.id)
}
