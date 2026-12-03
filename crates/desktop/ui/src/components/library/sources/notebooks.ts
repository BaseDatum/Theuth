import { Notebook } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as notebooksRequirements } from '@/components/notebooks/requirements'
import { useNotebooks } from '@/components/notebooks/useNotebooks'
import { openPopout } from '@/lib/popout'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'

export const notebooksSource: LibrarySource = {
  type: 'notebook',
  label: 'Notebooks',
  singular: 'Notebook',
  icon: Notebook,
  tint: 'bg-[var(--project-nile)]/14 text-[var(--project-nile)]',
  aliases: ['notebooks', 'nb'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const canNotebooks = supports(ctx.discovery, notebooksRequirements)
    const notebooksQ = useNotebooks(false, canNotebooks)

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canNotebooks) return []
      return (notebooksQ.data ?? []).map((nb) => ({
        key: `notebook:${nb.doc.id}`,
        id: nb.doc.id,
        type: 'notebook',
        title: nb.doc.title || 'Untitled notebook',
        meta: `${nb.sources} ${nb.sources === 1 ? 'source' : 'sources'} · ${nb.notes} ${nb.notes === 1 ? 'note' : 'notes'}`,
        project: (nb.project ?? nb.doc.project) ?? undefined,
        updatedAt: Number(nb.doc.updated_ms) || 0,
        open: () => void ctx.navigate({ to: '/notebooks/$id', params: { id: nb.doc.id } }),
        popout: ctx.canPopout
          ? () => void openPopout({ kind: 'page', path: `/notebooks/${encodeURIComponent(nb.doc.id)}` })
          : undefined,
        raw: { kind: 'notebook', notebook: nb },
      }))
    }, [canNotebooks, notebooksQ.data, ctx.navigate, ctx.canPopout])

    return {
      rows,
      loading: canNotebooks && notebooksQ.isPending,
      fetching: canNotebooks && notebooksQ.isFetching,
      error: notebooksQ.error ?? undefined,
      available: canNotebooks,
    }
  },
}
