import { useQuery } from '@tanstack/react-query'
import { Mic } from 'lucide-react'
import { useMemo } from 'react'
import { duration, stateLabel } from '@/components/meeting/MeetingList'
import { requirements as meetingRequirements } from '@/components/meeting/requirements'
import { toRef } from '@/lib/attach'
import { meetingsQuery } from '@/lib/meeting-project'
import { openPopout } from '@/lib/popout'
import { queryKeys } from '@/lib/rpc'
import { useQuerySupport } from '@/rpc/capabilities'
import { supports } from '@/rpc/discovery'
import type { LibraryRow, LibrarySource, LibrarySourceContext, LibrarySourceResult } from '../librarySources'
import { parseDateMs } from './helpers'

export const meetingsSource: LibrarySource = {
  type: 'meeting',
  label: 'Meetings',
  singular: 'Meeting',
  icon: Mic,
  tint: 'bg-[var(--project-carnelian)]/14 text-[var(--project-carnelian)]',
  aliases: ['meetings'],
  useRows(ctx: LibrarySourceContext): LibrarySourceResult {
    const hasMeetingQuery = useQuerySupport(['meeting_list'])
    const canMeetings = supports(ctx.discovery, meetingRequirements) && hasMeetingQuery
    const meetingsQ = useQuery({
      ...meetingsQuery(ctx.api, null),
      enabled: canMeetings,
    })

    const rows = useMemo<LibraryRow[]>(() => {
      if (!canMeetings) return []
      return (meetingsQ.data ?? []).map((m) => {
        const st = stateLabel(m.state)
        const metaParts = [m.process_name || null, m.duration_ms ? duration(m.duration_ms) : null].filter(Boolean)
        return {
          key: `meeting:${m.id}`,
          id: m.id,
          type: 'meeting',
          title: m.title || m.process_name || 'Untitled meeting',
          meta: metaParts.join(' · ') || null,
          project: m.project ?? undefined,
          updatedAt: parseDateMs(m.ended_at) || parseDateMs(m.started_at),
          statusTone: st === 'Recording' ? 'live' : null,
          badge: st !== 'Done' ? st : undefined,
          open: () => void ctx.navigate({ to: '/meetings/$id', params: { id: m.id } }),
          popout: ctx.canPopout
            ? () => void openPopout({ kind: 'page', path: `/meetings/${encodeURIComponent(m.id)}` })
            : undefined,
          attachRef: toRef({ kind: 'meeting', meeting: m }),
          onDelete: async () => {
            await ctx.api.meeting_delete(m.id)
            void ctx.queryClient.invalidateQueries({ queryKey: queryKeys.meetings })
          },
          raw: { kind: 'meeting', meeting: m },
        }
      })
    }, [canMeetings, meetingsQ.data, ctx.navigate, ctx.canPopout, ctx.api, ctx.queryClient])

    return {
      rows,
      loading: canMeetings && meetingsQ.isPending,
      fetching: canMeetings && meetingsQ.isFetching,
      error: meetingsQ.error ?? undefined,
      available: canMeetings,
    }
  },
}
