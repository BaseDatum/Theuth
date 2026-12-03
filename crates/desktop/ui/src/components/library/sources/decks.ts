import { Layers } from 'lucide-react'
import { useMemo } from 'react'
import { formatLivePillLabel, mapRuntimeStateToSummary } from '@/components/decks/deck-format'
import { requirements as deckRequirements } from '@/components/decks/requirements'
import { decksKey, useDecksList } from '@/components/decks/useDeckLive'
import { openPopout } from '@/lib/popout'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { parseDateMs } from './helpers'

export const decksSource: LibrarySource = {
  type: 'deck',
  label: 'Decks',
  singular: 'Deck',
  icon: Layers,
  tint: 'bg-[var(--project-malachite)]/14 text-[var(--project-malachite)]',
  aliases: ['decks'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasDeckQuery = useQuerySupport(['deck_list'])
    const canDecks = supports(ctx.discovery, deckRequirements) && hasDeckQuery
    const decksQ = useDecksList(50, canDecks)

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canDecks) return []
      return (decksQ.data ?? []).map((d) => {
        const summaryState = mapRuntimeStateToSummary(d.state, Boolean(d.pending_rev && !d.active_rev))
        const pill = formatLivePillLabel({
          state: summaryState,
          interval_secs: d.interval_secs ?? null,
          cron: d.cron ?? null,
        })
        const tone =
          summaryState === 'live'
            ? 'live'
            : summaryState === 'error'
              ? 'error'
              : summaryState === 'paused' || summaryState === 'pending_review' || d.stale
                ? 'warn'
                : null
        const metaParts = [
          `${d.section_count} ${d.section_count === 1 ? 'section' : 'sections'}`,
          d.description?.trim() || null,
        ].filter(Boolean)
        return {
          key: `deck:${d.id}`,
          id: d.id,
          type: 'deck',
          title: d.title || 'Untitled Deck',
          meta: metaParts.join(' · ') || null,
          updatedAt: parseDateMs(d.last_frame_at) || Number(d.updated_ms) || 0,
          statusTone: tone,
          badge: d.stale ? `${pill} · stale` : pill,
          copyIdToast: 'Copied Deck ID',
          open: () => void ctx.navigate({ to: '/decks/$id', params: { id: d.id } }),
          popout: ctx.canPopout
            ? () => void openPopout({ kind: 'deck', deck: d.id, title: d.title || 'Untitled Deck' })
            : undefined,
          onDelete: async () => {
            await ctx.api.doc_delete(d.id)
            void ctx.queryClient.invalidateQueries({ queryKey: decksKey })
          },
          raw: { kind: 'deck', deck: d },
        }
      })
    }, [canDecks, decksQ.data, ctx.navigate, ctx.canPopout, ctx.api, ctx.queryClient])

    return {
      rows,
      loading: canDecks && decksQ.isPending,
      fetching: canDecks && decksQ.isFetching,
      error: decksQ.error ?? undefined,
      available: canDecks,
    }
  },
}
