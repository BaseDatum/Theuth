import { useQuery } from '@tanstack/react-query'
import { MessageSquareQuote } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as notebooksRequirements } from '@/components/notebooks/requirements'
import { askKeys, useAskApi } from '@/lib/ask-rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS } from './helpers'

export const asksSource: LibrarySource = {
  type: 'ask',
  label: 'Asks',
  singular: 'Ask',
  icon: MessageSquareQuote,
  tint: 'bg-[var(--project-nile)]/14 text-[var(--project-nile)]',
  aliases: ['asks'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasAskQuery = useQuerySupport(['notebook_ask_list'])
    const canAsks = supports(ctx.discovery, notebooksRequirements) && hasAskQuery
    const askApi = useAskApi()
    const asksQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canAsks,
      queryKey: askKeys.list,
      queryFn: () => askApi.notebook_ask_list(null),
      refetchInterval: (q) => (q.state.data?.some((a) => !a.done) ? 5_000 : false),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canAsks || !asksQ.data?.length) return EMPTY_ROWS
      return asksQ.data.map((a) => ({
        key: `ask:${a.session}`,
        id: a.session,
        type: 'ask',
        title: a.question || 'Untitled ask',
        project: ctx.projectsBySession.get(a.session),
        meta: `${a.scope.length} ${a.scope.length === 1 ? 'notebook' : 'notebooks'}`,
        updatedAt: Number(a.created_ms) || 0,
        statusTone: a.done ? null : 'live',
        badge: a.done ? 'done' : 'running',
        open: () => void ctx.navigate({ to: '/ask/$session', params: { session: a.session } }),
        raw: { kind: 'ask', ask: a },
      }))
    }, [canAsks, asksQ.data, ctx.projectsBySession, ctx.navigate])

    const loading = canAsks && asksQ.isPending
    const fetching = canAsks && asksQ.isFetching
    const error = asksQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canAsks }),
      [rows, loading, fetching, error, canAsks],
    )
  },
}
