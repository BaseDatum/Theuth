import { useQuery } from '@tanstack/react-query'
import { Notebook } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as notebooksRequirements } from '@/components/notebooks/requirements'
import { notebookKeys, useNotebooksApi } from '@/lib/notebooks-rpc'
import { openPopout } from '@/lib/popout'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS } from './helpers'

export const notebooksSource: LibrarySource = {
  type: 'notebook',
  label: 'Notebooks',
  singular: 'Notebook',
  icon: Notebook,
  tint: 'bg-[var(--project-nile)]/14 text-[var(--project-nile)]',
  aliases: ['notebooks', 'nb'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasNotebookQuery = useQuerySupport(['notebook_list'])
    const canNotebooks = supports(ctx.discovery, notebooksRequirements)
    const nbApi = useNotebooksApi()
    const notebooksQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canNotebooks && hasNotebookQuery,
      queryKey: notebookKeys.list(false),
      queryFn: () => nbApi.notebook_list(false),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canNotebooks || !notebooksQ.data?.length) return EMPTY_ROWS
      return notebooksQ.data.map((nb) => ({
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

    const loading = canNotebooks && notebooksQ.isPending
    const fetching = canNotebooks && notebooksQ.isFetching
    const error = notebooksQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canNotebooks }),
      [rows, loading, fetching, error, canNotebooks],
    )
  },
}
