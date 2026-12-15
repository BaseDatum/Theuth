import { useQuery } from '@tanstack/react-query'
import { queryKeys, useApi } from '@/lib/rpc'
import type { Api } from '@/rpc/bindings/client'
import type { TerminalSummary } from '@/rpc/bindings/method.agent.output'

/** `list_terminals(session, descendants)`, polled while mounted: the selector's rows and each job's name/state. */
export const terminalsQuery = (api: Api, session: string) => ({
  queryKey: queryKeys.terminals(session),
  queryFn: () => api.list_terminals(session, true),
  staleTime: 0,
  refetchInterval: 5000,
  refetchIntervalInBackground: false,
})

/** The session's terminals and its subagents' (`terminalsQuery`), polled while the caller is mounted. */
export function useTerminals(session: string): TerminalSummary[] {
  const api = useApi()
  const { data = [] } = useQuery(terminalsQuery(api, session))
  return data
}
