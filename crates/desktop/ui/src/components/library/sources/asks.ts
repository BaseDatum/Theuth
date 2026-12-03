import { MessageSquareQuote } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as notebooksRequirements } from '@/components/notebooks/requirements'
import { useAskList } from '@/lib/ask-rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'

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
    const asksQ = useAskList()

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canAsks) return []
      return (asksQ.data ?? []).map((a) => ({
        key: `ask:${a.session}`,
        id: a.session,
        type: 'ask',
        title: a.question || 'Untitled ask',
        meta: `${a.scope.length} ${a.scope.length === 1 ? 'notebook' : 'notebooks'}`,
        updatedAt: Number(a.created_ms) || 0,
        statusTone: a.done ? null : 'live',
        badge: a.done ? 'done' : 'running',
        open: () => void ctx.navigate({ to: '/ask/$session', params: { session: a.session } }),
        raw: { kind: 'ask', ask: a },
      }))
    }, [canAsks, asksQ.data, ctx.navigate])

    return {
      rows,
      loading: canAsks && asksQ.isPending,
      fetching: canAsks && asksQ.isFetching,
      error: asksQ.error ?? undefined,
      available: canAsks,
    }
  },
}
