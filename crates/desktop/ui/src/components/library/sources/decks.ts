import { useQuery } from '@tanstack/react-query'
import { Layers } from 'lucide-react'
import { useEffect, useMemo } from 'react'
import { formatLivePillLabel, mapRuntimeStateToSummary } from '@/components/decks/deck-format'
import { requirements as deckRequirements } from '@/components/decks/requirements'
import { decksKey } from '@/components/decks/useDeckLive'
import type { DeckSummary } from '@/components/decks/types'
import { openPopout } from '@/lib/popout'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { onTopic } from '@/store/sessions'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS, parseDateMs } from './helpers'

const DECKS_LIMIT = 50
const decksQueryKey = () => [...decksKey, DECKS_LIMIT] as const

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
    const qc = ctx.queryClient
    useEffect(() => {
      const offDeck = onTopic('decks.changed@1', () => {
        void qc.invalidateQueries({ queryKey: decksKey })
      })
      const offDoc = onTopic('document.changed@1', (payload) => {
        const ev = payload as { kind?: string } | null
        if (!ev?.kind || ev.kind === 'deck') {
          void qc.invalidateQueries({ queryKey: decksKey })
        }
      })
      return () => {
        offDeck()
        offDoc()
      }
    }, [qc])
    const decksQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canDecks,
      queryKey: decksQueryKey(),
      queryFn: () => ctx.api.deck_list(DECKS_LIMIT) as unknown as Promise<DeckSummary[]>,
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canDecks || !decksQ.data?.length) return EMPTY_ROWS
      return decksQ.data.map((d) => {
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
          project: d.project ?? undefined,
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

    const loading = canDecks && decksQ.isPending
    const fetching = canDecks && decksQ.isFetching
    const error = decksQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canDecks }),
      [rows, loading, fetching, error, canDecks],
    )
  },
}
