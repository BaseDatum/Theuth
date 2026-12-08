import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect } from 'react'
import { errorText } from '@/components/settings/shared'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import type { ItemFilter } from '@/rpc/bindings/method.tasks.input'
import { useQuerySupport } from '@/rpc/capabilities'
import { on } from '@/store/sessions'
import { keys as taskKeys } from '../queries'

/** Query keys of the items board; `items` prefixes every list. */
export const itemKeys = {
  items: ['items'] as const,
  list: (f: ItemFilter) => ['items', 'list', f] as const,
}

/** `item_list`: every item the filter lets through, each with its tasks, counts, computed status and what waits on the user. */
export function useItems(filter: ItemFilter) {
  const supported = useQuerySupport(['item_list'])
  const api = useApi()
  return useQuery({ enabled: supported, queryKey: itemKeys.list(filter), queryFn: () => api.item_list(filter) })
}

// The same trailing debounce as `useLiveTasks`: `LIVE_MS` after the last event, never more than `LIVE_MAX_MS` behind the first.
const LIVE_MS = 250
const LIVE_MAX_MS = 1000

const registry = new WeakMap<ReturnType<typeof useQueryClient>, { refs: number; stop(): void }>()

/**
 * The items board follows changes made anywhere: `items.changed@1` (an item was created, updated, closed or had a task
 * moved) and `tasks.changed@1` (a task changed state, which moves the counts and the status). Ref-counted per
 * QueryClient, like `useLiveTasks`.
 */
export function useLiveItems(): void {
  const qc = useQueryClient()
  useEffect(() => {
    let entry = registry.get(qc)
    if (!entry) {
      let timer: ReturnType<typeof setTimeout> | undefined
      let first = 0
      const fire = () => {
        timer = undefined
        first = 0
        void qc.invalidateQueries({ queryKey: itemKeys.items })
      }
      const bump = () => {
        const now = Date.now()
        if (first === 0) first = now
        clearTimeout(timer)
        timer = setTimeout(fire, Math.max(0, Math.min(LIVE_MS, first + LIVE_MAX_MS - now)))
      }
      const offs = [on('items.changed@1', 'ItemChanged', bump), on('tasks.changed@1', 'TaskChanged', bump)]
      entry = {
        refs: 0,
        stop() {
          clearTimeout(timer)
          for (const off of offs) off()
        },
      }
      registry.set(qc, entry)
    }
    entry.refs++
    return () => {
      const cur = registry.get(qc)
      if (!cur) return
      cur.refs--
      if (cur.refs <= 0) {
        cur.stop()
        registry.delete(qc)
      }
    }
  }, [qc])
}

/**
 * Move a task into an item: `task_update(id, { item })`. The engine closes the source item when its last open task leaves;
 * the items and the task lists refetch on success, its refusal (another project, a closed item) is toasted verbatim.
 */
export function useMoveTaskToItem() {
  const api = useApi()
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id, item }: { id: string; item: string }) => api.task_update(id, { item }),
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: itemKeys.items })
      void qc.invalidateQueries({ queryKey: taskKeys.tasks })
    },
    onError: (e) => toast.error(errorText(e)),
  })
}
