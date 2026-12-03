import { useQuery } from '@tanstack/react-query'
import { StickyNote } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as notesRequirements } from '@/components/notes/requirements'
import { toRef } from '@/lib/attach'
import { fmtBytes } from '@/lib/files'
import { openPopout } from '@/lib/popout'
import { queryKeys } from '@/lib/rpc'
import type { DocSummary } from '@/rpc/bindings/method.agent.output'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, fetchNotesAndBoards, LIBRARY_QUERY_OPTIONS } from './helpers'

const selectNoteDocs = (docs: DocSummary[]): DocSummary[] => docs.filter((n) => n.kind !== 'board')

export const notesSource: LibrarySource = {
  type: 'note',
  label: 'Notes',
  singular: 'Note',
  icon: StickyNote,
  tint: 'bg-[var(--project-sand)]/16 text-[var(--project-sand)]',
  aliases: ['notes'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasDocQuery = useQuerySupport(['doc_list'])
    const canNotes = supports(ctx.discovery, notesRequirements)
    const notesQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canNotes && hasDocQuery,
      queryKey: queryKeys.notes,
      queryFn: () => fetchNotesAndBoards(ctx.api),
      select: selectNoteDocs,
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canNotes || !notesQ.data?.length) return EMPTY_ROWS
      return notesQ.data.map((n) => ({
        key: `note:${n.id}`,
        id: n.id,
        type: 'note',
        title: n.title || 'Untitled',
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
        raw: { kind: 'note', doc: n },
      }))
    }, [canNotes, notesQ.data, ctx.navigate, ctx.canPopout, ctx.api, ctx.queryClient])

    const loading = canNotes && notesQ.isPending
    const fetching = canNotes && notesQ.isFetching
    const error = notesQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canNotes }),
      [rows, loading, fetching, error, canNotes],
    )
  },
}
