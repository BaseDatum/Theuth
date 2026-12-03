import { BookOpen } from 'lucide-react'
import { useMemo } from 'react'
import { requirements as knowledgeRequirements } from '@/components/knowledge/requirements'
import { changedByDreaming } from '@/components/knowledge/status'
import { useKnowledgeList } from '@/components/knowledge/Tree'
import { toRef } from '@/lib/attach'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { parseDateMs } from './helpers'

export const knowledgeSource: LibrarySource = {
  type: 'knowledge',
  label: 'Knowledge',
  singular: 'Knowledge',
  icon: BookOpen,
  tint: 'bg-[var(--project-faience)]/14 text-[var(--project-faience)]',
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const canKnowledge = supports(ctx.discovery, knowledgeRequirements)
    const knowledgeQ = useKnowledgeList()

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canKnowledge) return []
      return (knowledgeQ.data ?? []).map((m) => {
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

    return {
      rows,
      loading: canKnowledge && knowledgeQ.isPending,
      fetching: canKnowledge && knowledgeQ.isFetching,
      error: knowledgeQ.error ?? undefined,
      available: canKnowledge,
    }
  },
}
