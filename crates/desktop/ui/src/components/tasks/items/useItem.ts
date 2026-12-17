import { QueryClient, QueryClientContext, useQuery } from '@tanstack/react-query'
import { useContext } from 'react'
import { useApi } from '@/lib/rpc'
import { supports } from '@/rpc/discovery'
import { useConnection } from '@/store/connection'

const IDLE_QUERY_CLIENT = new QueryClient()

function useOptionalApi() {
  try {
    return useApi()
  } catch {
    return null
  }
}

/** Query key for a single item (`item_get`). */
export const itemGetKey = (id: string) => ['items', 'get', id] as const

/**
 * Fetch a single item by UUID or key (`item_get`). Gracefully disabled when the engine
 * does not support `item_get`, when `useApi()` is unavailable, or outside a `QueryClientProvider`.
 */
export function useItem(id: string | undefined) {
  const supported = useConnection((s) => s.discovery.phase === 'legacy' || supports(s.discovery, { methods: ['item_get'] }))
  const api = useOptionalApi()
  const qc = useContext(QueryClientContext)
  const enabled = Boolean(id) && Boolean(qc) && supported && typeof api?.item_get === 'function'
  const query = useQuery(
    {
      enabled,
      queryKey: itemGetKey(id ?? ''),
      queryFn: () => api!.item_get(id!),
      retry: false,
    },
    qc ?? IDLE_QUERY_CLIENT,
  )
  return { ...query, enabled }
}
