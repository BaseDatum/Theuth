import { useQuery } from '@tanstack/react-query'
import { Presentation } from 'lucide-react'
import { useEffect, useMemo } from 'react'
import { requirements as whiteboardRequirements } from '@/components/whiteboard/requirements'
import { whiteboardsKey } from '@/components/whiteboard/useWhiteboards'
import { WHITEBOARD_KIND } from '@/components/whiteboard/wire'
import { toRef } from '@/lib/attach'
import { openPopout } from '@/lib/popout'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import { on } from '@/store/sessions'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS } from './helpers'

const WHITEBOARDS_LIMIT = 500
const whiteboardsQueryKey = () => [...whiteboardsKey, WHITEBOARDS_LIMIT] as const

export const whiteboardsSource: LibrarySource = {
  type: 'whiteboard',
  label: 'Whiteboards',
  singular: 'Whiteboard',
  icon: Presentation,
  tint: 'bg-[var(--project-lapis)]/14 text-[var(--project-lapis)]',
  aliases: ['whiteboards', 'wb', 'canvas'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasDocQuery = useQuerySupport(['doc_list'])
    const canWhiteboards = supports(ctx.discovery, whiteboardRequirements)
    const qc = ctx.queryClient
    useEffect(
      () => on('document.changed@1', 'DocumentChanged', () => void qc.invalidateQueries({ queryKey: whiteboardsKey })),
      [qc],
    )
    const whiteboardsQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canWhiteboards && hasDocQuery,
      queryKey: whiteboardsQueryKey(),
      queryFn: async () =>
        (await ctx.api.doc_list(WHITEBOARD_KIND, WHITEBOARDS_LIMIT)).sort(
          (a, b) => Number(b.updated_ms - a.updated_ms),
        ),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canWhiteboards || !whiteboardsQ.data?.length) return EMPTY_ROWS
      return whiteboardsQ.data.map((w) => ({
        key: `whiteboard:${w.id}`,
        id: w.id,
        type: 'whiteboard',
        title: w.title || 'Untitled whiteboard',
        project: w.project ?? undefined,
        updatedAt: Number(w.updated_ms) || 0,
        open: () => void ctx.navigate({ to: '/whiteboards/$id', params: { id: w.id } }),
        popout: ctx.canPopout
          ? () => void openPopout({ kind: 'page', path: `/whiteboards/${encodeURIComponent(w.id)}` })
          : undefined,
        attachRef: toRef({ kind: 'whiteboard', doc: w }),
        onDelete: async () => {
          await ctx.api.doc_delete(w.id)
          void ctx.queryClient.invalidateQueries({ queryKey: whiteboardsKey })
        },
        raw: { kind: 'whiteboard', doc: w },
      }))
    }, [canWhiteboards, whiteboardsQ.data, ctx.navigate, ctx.canPopout, ctx.api, ctx.queryClient])

    const loading = canWhiteboards && whiteboardsQ.isPending
    const fetching = canWhiteboards && whiteboardsQ.isFetching
    const error = whiteboardsQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canWhiteboards }),
      [rows, loading, fetching, error, canWhiteboards],
    )
  },
}
