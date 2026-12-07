// The node shells a user can come back to: the engine's live terminals (`terminals_list`) merged with this session's
// own records (`useUserTerminals`). A plain New terminal outlives its tile and the app, so after a relaunch the engine
// is the only place that still knows it; the local records add the display names and `endsOnClose` flags it does not.

import { type QueryClient, useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Api } from '@/rpc/bindings/client'
import type { TerminalInfo } from '@/rpc/bindings/method.agent.output'
import { type UserTerminal, useUserTerminals } from '@/store/terminals'

/** Prefix of every cached `terminals_list`; invalidate it after a shell ends. */
export const LIVE_TERMINALS_KEY = ['terminals_list'] as const

/** The engine reports its own terminals with its mesh name, a record may say `local`: both mean the same node. */
const norm = (engine: string): string => (engine === 'local' ? '' : engine)
const identity = (engine: string, shell: string): string => `${norm(engine)}:${shell}`

/** The listed terminals a user opened (`opener.kind === 'owner'`: login shells from New terminal and Open in CLI), never
 * the agent's PTY jobs, which carry `opener.kind === 'agent'` and a job id (`j1`), not a shell. */
export const ownerTerminals = (live: readonly TerminalInfo[] | undefined): TerminalInfo[] =>
  (live ?? []).filter((t) => t.opener.kind === 'owner')

/** Local records first, then each live terminal they do not already name (by `<engine>:<shell>`). */
export function mergeLiveTerminals(local: readonly UserTerminal[], live: readonly TerminalInfo[] | undefined): UserTerminal[] {
  const merged = [...local]
  const seen = new Set(local.map((t) => identity(t.engine, t.shell)))
  for (const t of ownerTerminals(live)) {
    const engine = norm(t.engine)
    const key = identity(engine, t.id)
    if (seen.has(key)) continue
    seen.add(key)
    merged.push({ engine, shell: t.id, name: t.name || t.command || t.id, node: engine || 'local' })
  }
  return merged
}

/** `useUserTerminals` plus the engine's live owner terminals. Refetched on mount and window focus (a shell can end or
 * appear from another window or machine); `enabled` gates the fetch, as does the engine not offering `terminals_list`. */
export function useLiveUserTerminals(api: Pick<Api, 'terminals_list'>, enabled = true): UserTerminal[] {
  const canQuery = useQuerySupport(['terminals_list'])
  const local = useUserTerminals((s) => s.terminals)
  const live = useQuery({
    queryKey: [...LIVE_TERMINALS_KEY, 'live'],
    queryFn: () => api.terminals_list(null),
    enabled: canQuery && enabled,
    staleTime: 5_000,
    refetchOnMount: 'always',
    refetchOnWindowFocus: true,
  })
  return useMemo(() => mergeLiveTerminals(local, live.data), [local, live.data])
}

/** End `terminal`'s shell (already exited or unreachable is swallowed), drop its record, and refresh the live list so the
 * row goes: the cached list loses it at once, the refetch confirms. */
export async function endLiveTerminal(api: Pick<Api, 'shell_close'>, qc: QueryClient, terminal: Pick<UserTerminal, 'engine' | 'shell'>): Promise<void> {
  try {
    await api.shell_close(terminal.shell, terminal.engine)
  } catch {
    // Already exited or the peer is gone.
  }
  useUserTerminals.getState().remove(terminal.engine, terminal.shell)
  qc.setQueriesData<TerminalInfo[]>({ queryKey: LIVE_TERMINALS_KEY }, (old) =>
    old?.filter((t) => identity(t.engine, t.id) !== identity(terminal.engine, terminal.shell)),
  )
  await qc.invalidateQueries({ queryKey: LIVE_TERMINALS_KEY })
}
