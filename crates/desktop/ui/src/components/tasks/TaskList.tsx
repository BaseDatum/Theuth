import { Link } from '@tanstack/react-router'
import { Circle, CornerLeftUp } from 'lucide-react'
import { Badge } from '@/components/ui/badge'
import { cn } from '@/lib/utils'
import type { Task } from '@/rpc/bindings/method.roster.output'
import { isMuted, mutedTitle } from './home'
import { age, ownerLabel } from './helpers'
import type { useMesh } from './queries'

const PRIORITY: Record<Task['priority'], string> = {
  urgent: 'border-danger-border text-danger',
  high: 'border-warning text-warning',
  medium: 'border-border-subtle text-fg-tertiary',
  low: 'border-border-subtle text-fg-tertiary',
}

/**
 * The board's other face: every task the board filters let through, one 32 px row each (the QueueList's rows), in the
 * order `listOrder` gave. One link per row, so Tab reaches it and Enter opens the task exactly like a card does. No
 * drag: moving a task between states is the board's. Rows truncate, so a 360 px phone scrolls vertically only.
 */
export function TaskList({
  tasks,
  parentTitles,
  mesh,
  returned,
}: {
  tasks: readonly Task[]
  parentTitles: ReadonlyMap<string, string>
  mesh: ReturnType<typeof useMesh>['data']
  /** 118: the task the user just came back from, ringed for a moment. */
  returned?: string | null
}) {
  if (tasks.length === 0) return <p className="p-6 text-center text-sm text-fg-tertiary">No tasks match these filters.</p>
  return (
    <ul aria-label="Tasks" className="flex flex-col divide-y divide-border-subtle border-b border-border-subtle text-[13px]">
      {tasks.map((t) => (
        <li key={t.id} data-task-id={t.id} title={mutedTitle(t, mesh)} className={cn(isMuted(t, mesh) && 'opacity-[.72] transition-opacity hover:opacity-100')}>
          <Link
            to="/tasks/$id"
            params={{ id: t.id }}
            className={cn(
              'flex h-8 min-w-0 items-center gap-2 px-3 outline-none hover:bg-layer-2 focus-visible:bg-layer-2 focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset',
              t.id === returned && 'bg-layer-2 ring-2 ring-primary/60 ring-inset',
            )}
          >
            <span className="w-12 shrink-0 truncate text-xs text-fg-tertiary sm:w-14" data-slot="state">
              {t.state}
            </span>
            {t.checkout && <Circle className="size-2 shrink-0 fill-success text-success" aria-label="in progress" />}
            <span className="min-w-0 flex-1 truncate">{t.title}</span>
            {t.parent && (
              <span className="hidden max-w-40 min-w-0 shrink items-center gap-1 text-[11px] text-fg-tertiary md:flex" title="Parent task">
                <CornerLeftUp className="size-3 shrink-0" aria-hidden />
                <span className="truncate">{parentTitles.get(t.parent) ?? `task ${t.parent.slice(-6)}`}</span>
              </span>
            )}
            <span className="flex w-16 shrink-0 sm:w-28">
              <Badge variant="secondary" className="max-w-full">
                <span className="truncate">{ownerLabel(t.owner)}</span>
              </Badge>
            </span>
            <span className="flex shrink-0 justify-end sm:w-16">
              {/* A phone has no room for the everyday priorities: only the ones that ask for attention show. */}
              <span className={cn('rounded-full border px-1.5 text-[10px] font-medium uppercase tracking-wide', PRIORITY[t.priority], (t.priority === 'medium' || t.priority === 'low') && 'hidden sm:inline')}>{t.priority}</span>
            </span>
            <span className="hidden w-8 shrink-0 text-right text-xs text-fg-tertiary tabular-nums sm:inline">{age(t.updated_ms)}</span>
          </Link>
        </li>
      ))}
    </ul>
  )
}
