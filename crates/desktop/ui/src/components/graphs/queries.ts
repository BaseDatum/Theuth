import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect } from 'react'
import { errorText } from '@/components/settings/shared'
import { keys as taskKeys } from '@/components/tasks/queries'
import { notify as toast } from '@/lib/notify'
import { useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import type { GraphDetail, GraphDiscardResult, GraphSummary } from '@/rpc/bindings/method.tasks.output'
import { on } from '@/store/sessions'

export const graphKeys = {
  all: ['graphs'] as const,
  list: (forTag?: string | null) => ['graphs', 'list', forTag ?? null] as const,
  detail: (name: string, version?: number | null) => ['graphs', 'detail', name, version ?? null] as const,
}

const liveGraphsRegistry = new WeakMap<ReturnType<typeof useQueryClient>, { refs: number; stop(): void }>()

/** Subscribe to `graphs.changed@1` so the Graphs view and open task graph sections refresh live. */
export function useLiveGraphs(): void {
  const qc = useQueryClient()
  useEffect(() => {
    let entry = liveGraphsRegistry.get(qc)
    if (!entry) {
      const off = on('graphs.changed@1', 'GraphChanged', () => {
        void qc.invalidateQueries({ queryKey: graphKeys.all })
      })
      entry = { refs: 0, stop: off }
      liveGraphsRegistry.set(qc, entry)
    }
    entry.refs++
    return () => {
      const cur = liveGraphsRegistry.get(qc)
      if (!cur) return
      cur.refs--
      if (cur.refs <= 0) {
        cur.stop()
        liveGraphsRegistry.delete(qc)
      }
    }
  }, [qc])
}

/** List all execution graphs (`graphs.list`), live-refreshed via `graphs.changed@1`. */
export function useGraphs(forTag?: string | null) {
  const supported = useQuerySupport(['graphs.list'])
  const api = useApi()
  useLiveGraphs()
  return useQuery({
    enabled: supported,
    queryKey: graphKeys.list(forTag),
    queryFn: (): Promise<GraphSummary[]> => api['graphs.list'](forTag ?? null),
  })
}

/** Read one execution graph (`graphs.get`), optionally pinned to a specific version (`0` = built-in, `>= 1` = approved). */
export function useGraphDetail(name: string | null, version?: number | null) {
  const supported = useQuerySupport(['graphs.get'])
  const api = useApi()
  useLiveGraphs()
  return useQuery({
    enabled: supported && name !== null && name.length > 0,
    queryKey: graphKeys.detail(name ?? '', version),
    queryFn: (): Promise<GraphDetail> => api['graphs.get'](name!, version ?? null),
  })
}

/** Owner-only `graphs.approve(name)`: approves draft or pending edit, updates cache, refreshes graphs and tasks. */
export function useApproveGraph(options?: { onSuccess?: (detail: GraphDetail) => void }) {
  const api = useApi()
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (name: string): Promise<GraphDetail> => api['graphs.approve'](name),
    onSuccess: (detail) => {
      qc.setQueryData(graphKeys.detail(detail.summary.name, null), detail)
      void qc.invalidateQueries({ queryKey: graphKeys.all })
      void qc.invalidateQueries({ queryKey: taskKeys.tasks })
      toast(`Approved graph ${detail.summary.name}${detail.version != null ? ` (v${detail.version})` : ''}`)
      options?.onSuccess?.(detail)
    },
    onError: (e) => toast.error(errorText(e)),
  })
}

/** Owner-only `graphs.discard(name)`: deletes a draft or reverts a pending edit to the latest approved version. */
export function useDiscardGraph(options?: { onSuccess?: (res: GraphDiscardResult) => void }) {
  const api = useApi()
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (name: string): Promise<GraphDiscardResult> => api['graphs.discard'](name),
    onSuccess: (res) => {
      void qc.invalidateQueries({ queryKey: graphKeys.all })
      void qc.invalidateQueries({ queryKey: taskKeys.tasks })
      toast(res.action === 'reverted' ? `Reverted ${res.name} to approved version` : `Discarded draft ${res.name}`)
      options?.onSuccess?.(res)
    },
    onError: (e) => toast.error(errorText(e)),
  })
}
