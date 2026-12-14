import { Link } from '@tanstack/react-router'
import { FolderGit2, GitBranch, Repeat, UserRound, Workflow } from 'lucide-react'
import { useMemo } from 'react'
import {
  currentHolderLabel,
  deriveStageHolders,
  END_STAGE,
  MANAGER_STAGE,
  parseGraphPin,
  roundRows,
} from '@/components/graphs/format'
import { GraphDiagram } from '@/components/graphs/GraphDiagram'
import { useGraphDetail } from '@/components/graphs/queries'
import { Badge } from '@/components/ui/badge'
import { Skeleton } from '@/components/ui/skeleton'
import { cn } from '@/lib/utils'
import type { MeshStatus } from '@/rpc/bindings/method.nodes.output'
import type { Task, TaskEvent } from '@/rpc/bindings/method.roster.output'
import { engineName } from './home'

/**
 * Graph section rendered on `/tasks/$id` for graph tasks (243 D18).
 * Shows the pinned graph, current stage highlighted, rounds per back edge, holder, and tree.
 * Returns `null` for freeform tasks.
 */
export function TaskGraphSection({
  task,
  events,
  mesh,
}: {
  task: Task
  events: readonly TaskEvent[]
  mesh: MeshStatus | undefined
}) {
  const pin = parseGraphPin(task.graph)
  if (!pin) return null
  return <TaskGraphSectionBody task={task} pin={pin} events={events} mesh={mesh} />
}

function TaskGraphSectionBody({
  task,
  pin,
  events,
  mesh,
}: {
  task: Task
  pin: { name: string; version: number | null }
  events: readonly TaskEvent[]
  mesh: MeshStatus | undefined
}) {
  const detail = useGraphDetail(pin.name, pin.version)
  const spec = detail.data?.graph ?? null
  const holders = useMemo(() => deriveStageHolders(task, events, spec), [task, events, spec])
  const holder = useMemo(() => currentHolderLabel(task, events, spec), [task, events, spec])
  const rounds = useMemo(() => roundRows(task.rounds, spec), [task.rounds, spec])
  const runtime = useMemo(
    () => ({
      currentStage: task.stage ?? null,
      rounds: task.rounds ?? {},
      holders,
      tree: task.tree ?? null,
    }),
    [task.stage, task.rounds, holders, task.tree],
  )

  const stageTone =
    task.stage === MANAGER_STAGE
      ? 'border-warning/50 bg-warning-bg text-warning'
      : task.stage === END_STAGE
        ? 'border-success/40 bg-success-bg text-success'
        : task.stage
          ? 'border-info/40 bg-info/10 text-info'
          : 'border-border-subtle bg-layer-2 text-fg-secondary'

  return (
    <section
      data-slot="task-graph-section"
      data-graph={task.graph ?? ''}
      aria-label="Execution graph"
      className="space-y-3"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="flex items-center gap-1.5 text-xs font-semibold tracking-wide text-fg-secondary uppercase">
          <Workflow className="size-3.5" aria-hidden />
          Execution graph
        </h3>
        <Link
          to="/graphs/$name"
          params={{ name: pin.name }}
          className="inline-flex items-center gap-1 rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-xs text-foreground transition-colors hover:bg-layer-2"
        >
          <span>{task.graph}</span>
        </Link>
      </div>

      {/* Runtime summary: current stage, holder, rounds per back edge, tree */}
      <dl className="grid gap-2 rounded-lg border border-border-subtle bg-layer-1 p-3 text-xs sm:grid-cols-2">
        <div className="flex items-center gap-2">
          <dt className="text-fg-tertiary">Stage</dt>
          <dd>
            <Badge
              variant="outline"
              data-slot="task-current-stage"
              data-stage={task.stage ?? ''}
              className={cn('font-mono text-[11px] font-medium', stageTone)}
            >
              {task.stage ?? 'not started'}
            </Badge>
          </dd>
        </div>

        <div className="flex items-center gap-2">
          <dt className="inline-flex items-center gap-1 text-fg-tertiary">
            <UserRound className="size-3" aria-hidden />
            Holder
          </dt>
          <dd data-slot="task-stage-holder" className="font-medium text-foreground">
            {holder ?? '—'}
          </dd>
        </div>

        {rounds.length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5 sm:col-span-2" data-slot="task-stage-rounds">
            <dt className="inline-flex items-center gap-1 text-fg-tertiary">
              <Repeat className="size-3" aria-hidden />
              Rounds
            </dt>
            <dd className="flex flex-wrap gap-1.5">
              {rounds.map((r) => (
                <span
                  key={r.key}
                  data-round-edge={r.key}
                  className="rounded border border-border-subtle bg-background px-1.5 py-0.5 font-mono text-[11px] text-foreground tabular-nums"
                >
                  {r.from} → {r.to}: {r.limit != null ? `${r.count}/${r.limit}` : `${r.count}×`}
                </span>
              ))}
            </dd>
          </div>
        )}

        {task.tree && (
          <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 sm:col-span-2" data-slot="task-stage-tree">
            <dt className="inline-flex items-center gap-1 text-fg-tertiary">
              <FolderGit2 className="size-3" aria-hidden />
              Tree
            </dt>
            <dd className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 font-mono text-[11px] text-foreground">
              <span className="truncate" title={task.tree.path}>
                {task.tree.path}
              </span>
              {task.tree.branch && (
                <span className="inline-flex items-center gap-0.5 text-fg-secondary">
                  <GitBranch className="size-3" aria-hidden />
                  {task.tree.branch}
                </span>
              )}
              {task.tree.head && (
                <span className="text-fg-tertiary" title={task.tree.head}>
                  {task.tree.head.slice(0, 7)}
                </span>
              )}
              <span className="text-fg-tertiary">on {engineName(mesh, task.tree.engine)}</span>
            </dd>
          </div>
        )}
      </dl>

      {/* Pinned graph diagram */}
      {detail.isPending && !spec && <Skeleton className="h-[260px] w-full rounded-lg" />}
      {spec && <GraphDiagram spec={spec} runtime={runtime} compact />}
      {detail.isError && !spec && (
        <p className="text-xs text-fg-tertiary">
          Graph definition <span className="font-mono">{task.graph}</span> is not cached on this engine yet.
        </p>
      )}
    </section>
  )
}
