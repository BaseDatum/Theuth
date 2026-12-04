import { useQuery } from '@tanstack/react-query'
import { Sparkles } from 'lucide-react'
import { useMemo } from 'react'
import { skillsRequirements } from '@/components/library/requirements'
import { queryKeys } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { EMPTY_ROWS, LIBRARY_QUERY_OPTIONS } from './helpers'

export const skillsSource: LibrarySource = {
  type: 'skill',
  label: 'Skills',
  singular: 'Skill',
  icon: Sparkles,
  tint: 'bg-[var(--project-plum)]/14 text-[var(--project-plum)]',
  aliases: ['skills'],
  global: true,
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasSkillsQuery = useQuerySupport(['list_skills'])
    const canSkills = supports(ctx.discovery, skillsRequirements) && hasSkillsQuery
    const skillsQ = useQuery({
      ...LIBRARY_QUERY_OPTIONS,
      enabled: canSkills,
      queryKey: queryKeys.skills,
      queryFn: () => ctx.api.list_skills(),
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canSkills || !skillsQ.data?.length) return EMPTY_ROWS
      return skillsQ.data.map((s) => ({
        key: `skill:${s.name}`,
        id: s.name,
        type: 'skill',
        sub: s.repo ? s.repo : 'local',
        title: s.name,
        meta: s.description || null,
        updatedAt: 0,
        badge: s.always ? 'always' : undefined,
        open: () => void ctx.navigate({ to: '/skills/$name', params: { name: s.name } }),
        raw: { kind: 'skill', skill: s },
      }))
    }, [canSkills, skillsQ.data, ctx.navigate])

    const loading = canSkills && skillsQ.isPending
    const fetching = canSkills && skillsQ.isFetching
    const error = skillsQ.error ?? undefined
    return useMemo(
      () => ({ rows, loading, fetching, error, available: canSkills }),
      [rows, loading, fetching, error, canSkills],
    )
  },
}
