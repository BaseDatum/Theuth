// Status-bar live state for webhook event endpoints (`events_list`, `events_receiver_status`).
// Pure state and model helpers; polling/refresh lives in `components/public-share/EventsChip.tsx`.

import { create } from 'zustand'
import type { EndpointView, ReceiverView } from '@/rpc/bindings/method.webhooks.output'

export type EventsStatusState = {
  receiver: ReceiverView | null
  endpoints: EndpointView[]
  loaded: boolean
  /** Incremented whenever total accepted deliveries increase after the initial baseline load, triggering one green dot ring blip. */
  blipSeq: number
  replace(receiver: ReceiverView | null, endpoints: readonly EndpointView[]): void
  setReceiver(receiver: ReceiverView | null): void
  reset(): void
}

function sumAccepted(endpoints: readonly EndpointView[]): number {
  let n = 0
  for (const ep of endpoints) n += ep.counters.accepted
  return n
}

const EMPTY = { receiver: null as ReceiverView | null, endpoints: [] as EndpointView[], loaded: false, blipSeq: 0 }

export const useEventsStatus = create<EventsStatusState>()((set) => ({
  ...EMPTY,
  replace: (receiver, endpoints) =>
    set((st) => {
      const next = [...endpoints]
      const grew = st.loaded && sumAccepted(next) > sumAccepted(st.endpoints)
      return {
        receiver,
        endpoints: next,
        loaded: true,
        blipSeq: grew ? st.blipSeq + 1 : st.blipSeq,
      }
    }),
  setReceiver: (receiver) => set({ receiver, loaded: true }),
  reset: () => set({ ...EMPTY }),
}))

/** Shorten a 16-char endpoint id path for the status-bar popover (`/k7Qx…vWb`). */
export function shortenEndpointPath(id: string): string {
  if (!id) return ''
  if (id.length <= 9) return `/${id}`
  return `/${id.slice(0, 4)}…${id.slice(-3)}`
}

/** Compact relative time since the last delivery (`just now`, `2m`, `1h`, `3d`), or `null` when never delivered. */
export function formatLastDelivery(lastMs: number | null, now: number): string | null {
  if (lastMs === null) return null
  const s = Math.max(0, Math.floor((now - lastMs) / 1000))
  if (s < 60) return 'just now'
  if (s < 3600) return `${Math.floor(s / 60)}m`
  if (s < 86_400) return `${Math.floor(s / 3600)}h`
  return `${Math.floor(s / 86_400)}d`
}

/** Total rejected requests across all endpoints. */
export function totalRejectedAll(endpoints: readonly EndpointView[]): number {
  let sum = 0
  for (const ep of endpoints) {
    for (const n of Object.values(ep.counters.rejected)) sum += n
  }
  return sum
}

/** Whether an endpoint awaits owner approval (new file or changed since last grant). */
export function isAwaitingApproval(ep: Pick<EndpointView, 'approval'>): boolean {
  return ep.approval === 'pending' || ep.approval === 'changed'
}

/** Whether the receiver share is on (live, starting/pending, or offline/reconnecting) rather than stopped/none. */
export function isReceiverActive(receiver: Pick<ReceiverView, 'state'> | null | undefined): boolean {
  if (!receiver) return false
  return receiver.state === 'live' || receiver.state === 'pending' || receiver.state === 'offline'
}

export type EventsChipModel = {
  host: string
  pendingCount: number
  invalidCount: number
  rejectedTotal: number
  tone: 'ok' | 'amber'
  /** Suffix shown in amber when endpoints await approval, e.g. `1 to approve`. */
  pendingLabel: string | null
  endpoints: readonly EndpointView[]
}

/** View model for the status-bar `EventsChip`; shown while the receiver share is active (even with zero endpoints), `null` when off/none. */
export function eventsChipModel(receiver: ReceiverView | null, endpoints: readonly EndpointView[]): EventsChipModel | null {
  if (!isReceiverActive(receiver)) return null
  let pendingCount = 0
  let invalidCount = 0
  for (const ep of endpoints) {
    if (isAwaitingApproval(ep)) pendingCount++
    else if (ep.approval === 'invalid') invalidCount++
  }
  const rejectedTotal = totalRejectedAll(endpoints)
  const host = receiver?.host ?? ''
  return {
    host,
    pendingCount,
    invalidCount,
    rejectedTotal,
    tone: pendingCount > 0 ? 'amber' : 'ok',
    pendingLabel: pendingCount > 0 ? `${pendingCount} to approve` : null,
    endpoints,
  }
}
