import { withCapability } from '@/rpc/capabilities'
import { requirements } from '@/components/tasks/requirements'
import { createFileRoute, redirect } from '@tanstack/react-router'
import { Board } from '@/components/tasks/Board'
import { type BoardSearch, boardEntryRedirect, parseBoardSearch, recallBoard } from '@/components/tasks/boardMemory'
import { MAIN_LENS, toOrderedLenses } from '@/lib/lens'
import { usePanes } from '@/lib/panes'

export type { BoardSearch }

export const Route = createFileRoute('/tasks/')({
  validateSearch: parseBoardSearch,
  // 118 / 233: a bare `/tasks` restores this Space's last filters without redirecting a Space to another Space's project.
  beforeLoad: ({ cause, search }) => {
    const panes = usePanes.getState()
    const active = toOrderedLenses(panes.workspaces).find((s) => s.id === panes.activeWorkspaceId) ?? MAIN_LENS
    const to = boardEntryRedirect(cause, search, recallBoard(undefined, active.id), active.projects)
    if (to) throw redirect({ to: '/tasks', search: to, replace: true })
  },
  component: withCapability(Board, requirements),
})
