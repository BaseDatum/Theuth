// Per-engine Zustand store for Design 239 approval explanations (single cards & groups).
// Keyed by approval id (single) or group id (`group:<root>:<tool>:<risk>:<seq>`).
// Kept free of `@/lib/*` runtime imports so `engine-scope.tsx` can instantiate it without cycles.

import { useSyncExternalStore } from 'react'
import { type StoreApi, createStore } from 'zustand'
import type { ApprovalExplained } from '@/lib/approval-ux-wire'
import { type ScopedStore, active, useScope } from './engine-scope'

export interface ApprovalExplainStore {
  byId: Record<string, ApprovalExplained>
  apply(event: ApprovalExplained): void
  markExplaining(id: string, session: string, groupId?: string | null): void
  remove(id: string): void
  withdraw(sessions: ReadonlySet<string>): void
  clear(): void
}

export type ApprovalExplainApi = StoreApi<ApprovalExplainStore>

export const createApprovalExplain = (): ApprovalExplainApi =>
  createStore<ApprovalExplainStore>()((set) => ({
    byId: {},
    apply: (event) =>
      set((s) => ({
        byId: { ...s.byId, [event.id]: event },
      })),
    markExplaining: (id, session, groupId) =>
      set((s) => ({
        byId: {
          ...s.byId,
          [id]: {
            type: 'ApprovalExplained',
            id,
            session,
            ...(groupId ? { group_id: groupId } : {}),
            state: 'explaining',
          },
        },
      })),
    remove: (id) =>
      set((s) => {
        if (!(id in s.byId)) return s
        const next = { ...s.byId }
        delete next[id]
        return { byId: next }
      }),
    withdraw: (sessions) =>
      set((s) => {
        let changed = false
        const next: Record<string, ApprovalExplained> = {}
        for (const [k, v] of Object.entries(s.byId)) {
          if (sessions.has(v.session)) changed = true
          else next[k] = v
        }
        return changed ? { byId: next } : s
      }),
    clear: () => set((s) => (Object.keys(s.byId).length === 0 ? s : { byId: {} })),
  }))

// Uses `useSyncExternalStore` with live `getState()` as server snapshot (matching `store/double.ts`)
// so both browser renders and SSR (`renderToStaticMarkup`) see the current explanation state.
const explainHook = <U = ApprovalExplainStore,>(
  selector: (s: ApprovalExplainStore) => U = (s) => s as unknown as U,
): U => {
  const store = useScope().approvalExplain
  const read = () => selector(store.getState())
  return useSyncExternalStore(store.subscribe, read, read)
}
for (const k of ['getState', 'getInitialState', 'setState', 'subscribe'] as const) {
  Object.defineProperty(explainHook, k, { get: () => active().approvalExplain[k] })
}

export const useApprovalExplain = explainHook as unknown as ScopedStore<ApprovalExplainStore>
