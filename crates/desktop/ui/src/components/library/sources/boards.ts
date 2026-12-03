import { LayoutPanelTop } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as notesRequirements } from '@/components/notes/requirements'
import { useNotes } from '@/components/notes/useNotes'
import { toRef } from '@/lib/attach'
import { fmtBytes } from '@/lib/files'
import { openPopout } from '@/lib/popout'
import { queryKeys } from '@/lib/rpc'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'

export const boardsSource: LibrarySource = {
  type: 'board',
  label: 'Boards',
  singular: 'Board',
  icon: LayoutPanelTop,
  tint: 'bg-[var(--project-umber)]/14 text-[var(--project-umber)]',
  aliases: ['boards'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const canNotes = supports(ctx.discovery, notesRequirements)
    const notesQ = useNotes(canNotes)

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canNotes) return []
      return (notesQ.data ?? [])
        .filter((n) => n.kind === 'board')
        .map((n) => ({
          key: `board:${n.id}`,
          id: n.id,
          type: 'board',
          title: n.title || 'Untitled board',
          meta: n.bytes > 0 ? fmtBytes(n.bytes) : null,
          project: n.project ?? undefined,
          updatedAt: Number(n.updated_ms) || 0,
          open: () => void ctx.navigate({ to: '/notes/$id', params: { id: n.id } }),
          popout: ctx.canPopout ? () => void openPopout({ kind: 'note', doc: n.id }) : undefined,
          attachRef: toRef({ kind: 'note', doc: n }),
          onDelete: async () => {
            await ctx.api.doc_delete(n.id)
            void ctx.queryClient.invalidateQueries({ queryKey: queryKeys.notes })
          },
          raw: { kind: 'board', doc: n },
        }))
    }, [canNotes, notesQ.data, ctx.navigate, ctx.canPopout, ctx.api, ctx.queryClient])

    return {
      rows,
      loading: canNotes && notesQ.isPending,
      fetching: canNotes && notesQ.isFetching,
      error: notesQ.error ?? undefined,
      available: canNotes,
    }
  },
}
