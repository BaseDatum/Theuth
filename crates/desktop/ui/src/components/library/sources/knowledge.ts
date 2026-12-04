import { useQuery } from '@tanstack/react-query'
import { BookOpen } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as knowledgeRequirements } from '@/components/knowledge/requirements'
import { changedByDreaming } from '@/components/knowledge/status'
import { toRef } from '@/lib/attach'
import { queryKeys } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS, parseDateMs } from './helpers'

export const knowledgeSource: LibrarySource = {
  type: 'knowledge',
  label: 'Knowledge',
  singular: 'Knowledge',
  icon: BookOpen,
  tint: 'bg-[var(--project-faience)]/14 text-[var(--project-faience)]',
  global: true,
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasKnowledgeQuery = useQuerySupport(['knowledge_list'])
    const canKnowledge = supports(ctx.discovery, knowledgeRequirements)
    const knowledgeQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canKnowledge && hasKnowledgeQuery,
      queryKey: queryKeys.knowledgeList,
      queryFn: () => ctx.api.knowledge_list(null, null, null, 100000),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canKnowledge || !knowledgeQ.data?.length) return EMPTY_ROWS
      return knowledgeQ.data.map((m) => {
        const dreaming = changedByDreaming(m)
        const statusText = m.status && m.status !== 'tidy' ? m.status : null
        const metaParts = [m.id, statusText].filter(Boolean)
        return {
          key: `knowledge:${m.id}`,
          id: m.id,
          type: 'knowledge',
          sub: m.type || 'concept',
          title: m.title || m.id,
          meta: metaParts.join(' · ') || null,
          updatedAt: parseDateMs(m.consolidated_at) || parseDateMs(m.timestamp) || parseDateMs(m.verified),
          statusTone: dreaming ? 'warn' : null,
          badge: statusText ?? undefined,
          tags: m.tags,
          open: () => void ctx.navigate({ to: '/knowledge/$', params: { _splat: m.id } }),
          attachRef: toRef({ kind: 'knowledge', meta: m }),
          raw: { kind: 'knowledge', meta: m },
        }
      })
    }, [canKnowledge, knowledgeQ.data, ctx.navigate])

    const loading = canKnowledge && knowledgeQ.isPending
    const fetching = canKnowledge && knowledgeQ.isFetching
    const error = knowledgeQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canKnowledge }),
      [rows, loading, fetching, error, canKnowledge],
    )
  },
}
