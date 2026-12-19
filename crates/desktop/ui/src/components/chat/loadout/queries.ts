import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef } from 'react'
import { profileDisplayName } from '@/components/profiles/format'
import { useAction } from '@/components/settings/shared'
import { queryKeys, useApi } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import type { SessionLoadout, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { useSessionField } from '@/store/sessions'
import { notify } from '@/lib/notify'

export const loadoutKey = (session: string) => ['session-loadout', session] as const

/** Whether the connected engine can report a session's loadout (`session_loadout`). Older engines cannot: hide the chip, do not call. */
export function useLoadoutSupported(): boolean {
  return useQuerySupport(['session_loadout'])
}

/**
 * `session_loadout(session)`: the effective, frozen loadout and the on-request loads logged for it. Always refetched
 * when a view of it mounts (the popover opening is that mount): the engine sends no event when a group is loaded.
 */
export function useSessionLoadout(session: string) {
  const supported = useLoadoutSupported()
  const api = useApi()
  return useQuery({ enabled: supported && !!session, queryKey: loadoutKey(session), queryFn: () => api.session_loadout(session), refetchOnMount: 'always' })
}

/** A turn that just ended may have loaded a group on request: refetch the loadout then (the chip and an open popover). */
export function useRefreshLoadoutAtTurnEnd(session: string): void {
  const qc = useQueryClient()
  const running = useSessionField(session, 'running') === true
  const was = useRef(running)
  useEffect(() => {
    if (was.current && !running) void qc.invalidateQueries({ queryKey: loadoutKey(session) })
    was.current = running
  }, [running, session, qc])
}

/** What the chip says: the stacked profile names (`Coding + Testing`), `Everything`, or `Base tools` when no profile produced it. */
export function loadoutLabel(l: Pick<SessionLoadout, 'is_everything' | 'profiles'>): string {
  if (l.is_everything) return 'Everything'
  return l.profiles.length > 0 ? l.profiles.map(profileDisplayName).join(' + ') : 'Base tools'
}

/**
 * The session's `never` list in the form `session_restart_with_profiles` takes (`cat:<group>`, `tool:<name>`,
 * `mcp:<server>`, `mcp:*`), rebuilt from the frozen loadout so a restart never widens what this chat forbade. Empty
 * when it forbade nothing. (`tools_extra` is NOT rebuilt: `extra_tools` mixes the old profiles' own tools in.)
 */
export function neverEntries(l: Pick<SessionLoadout, 'never_groups' | 'never_tools' | 'never_mcp' | 'never_all_mcp'>): string[] {
  return [...l.never_groups.map((g) => `cat:${g}`), ...l.never_tools.map((t) => `tool:${t}`), ...(l.never_all_mcp ? ['mcp:*'] : l.never_mcp.map((s) => `mcp:${s}`))]
}

/**
 * The chats the engine's `session_restart_with_profiles` refuses because they always run on Everything:
 * only the root `theuth` desk (`parent === null && desk === 'theuth'`). Owner chats default to Everything
 * when created without a profile choice, and accept chosen profiles at creation or via Restart.
 */
export function lockedToEverything(row: Pick<SessionSummary, 'parent' | 'desk' | 'kind' | 'stream_of'> | undefined): boolean {
  if (!row || row.parent) return false
  return row.desk === 'theuth'
}

export type RestartVars = { profiles: string[]; tools_extra: string[] | null; never: string[] | null }

/** `session_restart_with_profiles(session, profiles, tools_extra, never)`; a failure is read from `.error`, not toasted; what the parent's limits dropped is. */
export function useRestartWithProfiles(session: string, opts: { onSuccess: (newSession: string) => void }) {
  const api = useApi()
  return useAction((v: RestartVars) => api.session_restart_with_profiles(session, v.profiles, v.tools_extra, v.never), {
    keys: [queryKeys.sessions],
    onSuccess: (result) => {
      // A restarted subagent keeps its parent's tools or fewer (unless the owner allows more): say what that cut.
      if (result.dropped && result.dropped.length > 0) notify(`Limited to the parent’s tools; dropped: ${result.dropped.join(', ')}`)
      opts.onSuccess(result.new_session)
    },
    onError: () => undefined,
  })
}
