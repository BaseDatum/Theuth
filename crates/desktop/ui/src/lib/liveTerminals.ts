// The node shells a user can come back to: the engine's live terminals (`terminals_list`) merged with this session's
// own records (`useUserTerminals`). A plain New terminal outlives its tile and the app, so after a relaunch the engine
// is the only place that still knows it; the local records add the display names and `endsOnClose` flags it does not.

import { type QueryClient, useQuery } from '@tanstack/react-query'
import { useMemo } from 'react'
import { useMesh } from '@/components/tasks/queries'
import { notify as toast } from '@/lib/notify'
import { useQuerySupport } from '@/rpc/capabilities'
import type { Api } from '@/rpc/bindings/client'
import type { TerminalInfo } from '@/rpc/bindings/method.agent.output'
import { type UserTerminal, useUserTerminals } from '@/store/terminals'

/** Prefix of every cached `terminals_list`; invalidate it after a shell ends. */
export const LIVE_TERMINALS_KEY = ['terminals_list'] as const

/** Which listed terminals to offer: the node shells a user opened (`'node-shells'`: `opener.kind === 'owner'`, what the
 * Library lists) or every terminal the engine lists, the agent's PTY jobs (`opener.kind === 'agent'`, ids like `j1`)
 * included (`'all'`: what the composer's attach picker offers). */
export type TerminalScope = 'node-shells' | 'all'

/** The engine reports its own terminals with its mesh name, a record may say `local`, or `''` (`engine_shell` answers
 * with the durable store's engine, `''` on a lone engine, and the client falls back to the mesh `self_id` or `''`):
 * all of those, and this engine's own id (`selfId`), name the same node. */
const norm = (engine: string, selfId?: string): string => (engine === 'local' || (selfId !== undefined && selfId !== '' && engine === selfId) ? '' : engine)
const identity = (engine: string, shell: string, selfId?: string): string => `${norm(engine, selfId)}:${shell}`

/** The listed terminals a user opened (`opener.kind === 'owner'`: login shells from New terminal and Open in CLI), never
 * the agent's PTY jobs, which carry `opener.kind === 'agent'` and a job id (`j1`), not a shell. */
export const ownerTerminals = (live: readonly TerminalInfo[] | undefined): TerminalInfo[] =>
  (live ?? []).filter((t) => t.opener.kind === 'owner')

/** Local records first, then each listed terminal of `scope` they do not already name (by `<engine>:<shell>`, this
 * engine's `selfId` and `''` being one node). */
export function mergeLiveTerminals(
  local: readonly UserTerminal[],
  live: readonly TerminalInfo[] | undefined,
  scope: TerminalScope = 'node-shells',
  selfId?: string,
): UserTerminal[] {
  const merged = [...local]
  const seen = new Set(local.map((t) => identity(t.engine, t.shell, selfId)))
  for (const t of scope === 'all' ? (live ?? []) : ownerTerminals(live)) {
    const engine = norm(t.engine, selfId)
    const key = identity(engine, t.id)
    if (seen.has(key)) continue
    seen.add(key)
    merged.push({ engine, shell: t.id, name: t.name || t.command || t.id, node: scope === 'all' ? engine : engine || 'local' })
  }
  return merged
}

/** `useUserTerminals` plus the engine's live terminals of `scope`. One cached fetch serves every scope (the list is
 * filtered here, not in the query). Refetched on mount and window focus (a shell can end or appear from another window
 * or machine); `enabled` gates the fetch, as does the engine not offering `terminals_list`. */
export function useLiveUserTerminals(api: Pick<Api, 'terminals_list'>, enabled = true, scope: TerminalScope = 'node-shells'): UserTerminal[] {
  const canQuery = useQuerySupport(['terminals_list'])
  const local = useUserTerminals((s) => s.terminals)
  const selfId = useMesh().data?.self_id
  const live = useQuery({
    queryKey: [...LIVE_TERMINALS_KEY, 'live'],
    queryFn: () => api.terminals_list(null),
    enabled: canQuery && enabled,
    staleTime: 5_000,
    refetchOnMount: 'always',
    refetchOnWindowFocus: true,
  })
  return useMemo(() => mergeLiveTerminals(local, live.data, scope, selfId), [local, live.data, scope, selfId])
}

/** Whether ending `terminal` needs a confirm. Only a row known to be a plain New terminal ends at once: a record of this
 * session (`local` holds the very object, as `mergeLiveTerminals` keeps them) that is not an Open in CLI one
 * (`endsOnClose`) nor the engine's `main` shell. Anything else could be running a CLI: an Open in CLI record, `main`, and
 * every engine-only row (after a relaunch nothing says what it runs). */
export const endNeedsConfirm = (local: readonly UserTerminal[], terminal: UserTerminal): boolean =>
  !(local.includes(terminal) && !terminal.endsOnClose && terminal.shell !== 'main')

const errorText = (e: unknown): string => (e instanceof Error ? e.message : String(e))

/** A `shell_close` failure that only says the shell is already gone. */
const GONE = /not found|no such|unknown shell|already|exited/i

/** End `terminal`'s shell, drop its record, and refresh the live list so the row goes: the cached list loses it at
 * once, the refetch confirms (also after a failure, which shows a toast with the error unless it says the shell is
 * already gone). `selfId` is this engine's mesh id (see `mergeLiveTerminals`). */
export async function endLiveTerminal(
  api: Pick<Api, 'shell_close'>,
  qc: QueryClient,
  terminal: Pick<UserTerminal, 'engine' | 'shell'>,
  selfId?: string,
): Promise<void> {
  try {
    await api.shell_close(terminal.shell, terminal.engine)
  } catch (e: unknown) {
    if (!GONE.test(errorText(e))) toast.error(errorText(e))
  }
  useUserTerminals.getState().remove(terminal.engine, terminal.shell)
  const gone = identity(terminal.engine, terminal.shell, selfId)
  qc.setQueriesData<TerminalInfo[]>({ queryKey: LIVE_TERMINALS_KEY }, (old) => old?.filter((t) => identity(t.engine, t.id, selfId) !== gone))
  await qc.invalidateQueries({ queryKey: LIVE_TERMINALS_KEY })
}
