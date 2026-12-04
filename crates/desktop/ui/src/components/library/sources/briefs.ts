import { useQuery } from '@tanstack/react-query'
import { FileText } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as meetingRequirements } from '@/components/meeting/requirements'
import { queryKeys } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS, parseDateMs } from './helpers'

export const briefsSource: LibrarySource = {
  type: 'brief',
  label: 'Briefs',
  singular: 'Brief',
  icon: FileText,
  tint: 'bg-[var(--project-carnelian)]/14 text-[var(--project-carnelian)]',
  aliases: ['briefs'],
  global: true,
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasBriefQuery = useQuerySupport(['brief_list'])
    const canBriefs = supports(ctx.discovery, meetingRequirements) && hasBriefQuery
    const briefsQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canBriefs,
      queryKey: queryKeys.briefsList(null),
      queryFn: () => ctx.api.brief_list(null, 50),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canBriefs || !briefsQ.data?.length) return EMPTY_ROWS
      return briefsQ.data.map((b) => {
        const metaParts = [b.uses > 0 ? `used ${b.uses}x` : null, b.bullets[0] ?? null].filter(Boolean)
        return {
          key: `brief:${b.id}`,
          id: b.id,
          type: 'brief',
          sub: b.source || undefined,
          title: b.title || 'Untitled brief',
          meta: metaParts.join(' · ') || null,
          updatedAt: parseDateMs(b.updated_at) || parseDateMs(b.created_at),
          tags: b.tags,
          open: () => void ctx.navigate({ to: '/meetings/briefs', search: { id: b.id } }),
          onDelete: async () => {
            await ctx.api.brief_delete(b.id)
            void ctx.queryClient.invalidateQueries({ queryKey: queryKeys.briefs })
          },
          raw: { kind: 'brief', brief: b },
        }
      })
    }, [canBriefs, briefsQ.data, ctx.navigate, ctx.api, ctx.queryClient])

    const loading = canBriefs && briefsQ.isPending
    const fetching = canBriefs && briefsQ.isFetching
    const error = briefsQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canBriefs }),
      [rows, loading, fetching, error, canBriefs],
    )
  },
}
