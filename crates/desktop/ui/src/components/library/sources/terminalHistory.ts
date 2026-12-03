import { useQuery } from '@tanstack/react-query'
import { Terminal } from 'lucide-react'
import { useMemo } from 'react'
import { openPopout } from '@/lib/popout'
import { queryKeys } from '@/lib/rpc'
// 234-TEMP(wire): swap for `@/rpc/bindings/*` once bindings regenerate.
import type { TerminalRecord } from '@/lib/terminal-history-types'
import type { MethodMap } from '@/rpc/bindings/client'
import { useQuerySupport } from '@/rpc/capabilities'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'

const HISTORY_LIST_LIMIT = 100

// 234-TEMP(wire): `'terminal_history_list'` lands in `MethodMap` after wire binding regeneration.
const TERMINAL_HISTORY_METHODS = ['terminal_history_list' as keyof MethodMap] as const

function historyBadge(record: TerminalRecord): string {
  if (record.state === 'running') return 'running'
  return record.exit ?? record.state
}

function historyStatusTone(record: TerminalRecord): LibraryRow['statusTone'] {
  if (record.state === 'running') return 'live'
  if (record.state === 'lost') return 'warn'
  if (record.exit_code !== null && record.exit_code !== 0) return 'error'
  if (record.exit && record.exit !== 'exited 0') return 'error'
  return null
}

function historyMeta(record: TerminalRecord): string | null {
  const cwd = record.last_cwd || record.cwd
  const engine = record.engine || 'local'
  const parts = [cwd || null, engine].filter(Boolean)
  return parts.length > 0 ? parts.join(' · ') : null
}

export const terminalHistorySource: LibrarySource = {
  type: 'terminal',
  label: 'Terminals',
  singular: 'Terminal',
  icon: Terminal,
  tint: 'bg-[var(--project-slate)]/16 text-[var(--project-slate)]',
  subTypes: [{ value: 'history', label: 'History' }],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const supported = useQuerySupport(TERMINAL_HISTORY_METHODS)
    const historyQ = useQuery({
      enabled: ctx.active && supported,
      queryKey: queryKeys.terminalHistoryList({ limit: HISTORY_LIST_LIMIT }),
      queryFn: async () => {
        if (typeof ctx.api.terminal_history_list !== 'function') {
          return { records: [], next_cursor: null, has_more: false }
        }
        return ctx.api.terminal_history_list({ limit: HISTORY_LIST_LIMIT })
      },
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!supported) return []
      return (historyQ.data?.records ?? []).map((record) => ({
        key: `terminal:history:${record.id}`,
        id: record.id,
        type: 'terminal',
        sub: 'history',
        title: record.name || record.command,
        project: record.session_id ? ctx.projectsBySession.get(record.session_id) : undefined,
        updatedAt: Number(record.updated_ms),
        badge: historyBadge(record),
        statusTone: historyStatusTone(record),
        meta: historyMeta(record),
        open: () => void ctx.navigate({ to: '/terminals/$id', params: { id: record.id } }),
        popout: ctx.canPopout
          ? () => void openPopout({ kind: 'page', path: `/terminals/${encodeURIComponent(record.id)}` })
          : undefined,
        onDelete:
          typeof ctx.api.terminal_history_delete === 'function'
            ? async () => {
                await ctx.api.terminal_history_delete(record.id)
                void ctx.queryClient.invalidateQueries({ queryKey: queryKeys.terminalHistory })
              }
            : undefined,
        raw: { kind: 'terminal-history', record },
      }))
    }, [supported, historyQ.data, ctx.projectsBySession, ctx.navigate, ctx.canPopout, ctx.api, ctx.queryClient])

    return {
      rows,
      loading: ctx.active && supported && historyQ.isPending,
      fetching: ctx.active && supported && historyQ.isFetching,
      error: historyQ.error ?? undefined,
      available: supported,
    }
  },
}
