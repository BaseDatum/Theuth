import { useQuery } from '@tanstack/react-query'
import { FileText } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as meetingRequirements } from '@/components/meeting/requirements'
import { queryKeys } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { parseDateMs } from './helpers'

export const briefsSource: LibrarySource = {
  type: 'brief',
  label: 'Briefs',
  singular: 'Brief',
  icon: FileText,
  tint: 'bg-[var(--project-carnelian)]/14 text-[var(--project-carnelian)]',
  aliases: ['briefs'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasBriefQuery = useQuerySupport(['brief_list'])
    const canBriefs = supports(ctx.discovery, meetingRequirements) && hasBriefQuery
    const briefsQ = useQuery({
      enabled: canBriefs,
      queryKey: queryKeys.briefsList(null),
      queryFn: () => ctx.api.brief_list(null, 50),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canBriefs) return []
      return (briefsQ.data ?? []).map((b) => {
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

    return {
      rows,
      loading: canBriefs && briefsQ.isPending,
      fetching: canBriefs && briefsQ.isFetching,
      error: briefsQ.error ?? undefined,
      available: canBriefs,
    }
  },
}
