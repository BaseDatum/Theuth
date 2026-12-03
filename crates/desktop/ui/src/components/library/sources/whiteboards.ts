import { Presentation } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as whiteboardRequirements } from '@/components/whiteboard/requirements'
import { useWhiteboards, whiteboardsKey } from '@/components/whiteboard/useWhiteboards'
import { toRef } from '@/lib/attach'
import { openPopout } from '@/lib/popout'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'

export const whiteboardsSource: LibrarySource = {
  type: 'whiteboard',
  label: 'Whiteboards',
  singular: 'Whiteboard',
  icon: Presentation,
  tint: 'bg-[var(--project-lapis)]/14 text-[var(--project-lapis)]',
  aliases: ['whiteboards', 'wb', 'canvas'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const canWhiteboards = supports(ctx.discovery, whiteboardRequirements)
    const whiteboardsQ = useWhiteboards(500, canWhiteboards)

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canWhiteboards) return []
      return (whiteboardsQ.data ?? []).map((w) => ({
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

    return {
      rows,
      loading: canWhiteboards && whiteboardsQ.isPending,
      fetching: canWhiteboards && whiteboardsQ.isFetching,
      error: whiteboardsQ.error ?? undefined,
      available: canWhiteboards,
    }
  },
}
