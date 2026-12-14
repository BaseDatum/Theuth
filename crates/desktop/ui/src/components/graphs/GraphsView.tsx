import { useNavigate } from '@tanstack/react-router'
import { Check, ChevronLeft, Lock, Shield, Trash2, TriangleAlert, Workflow, Wrench } from 'lucide-react'
import { useMemo, useState } from 'react'
import { CodeTokens } from '@/components/cells/CodeTokens'
import { SectionBand } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { MobileScreen } from '@/components/ui/safe-chrome'
import { Skeleton } from '@/components/ui/skeleton'
import { useIsMobile } from '@/hooks/use-mobile'
import { cn } from '@/lib/utils'
import type { GraphDetail, GraphStatus, GraphSummary } from '@/rpc/bindings/method.tasks.output'
import { formatAction, formatTransitionLabel, formatTree, statusInfo } from './format'
import { GraphDiagram } from './GraphDiagram'
import { PendingDiff } from './PendingDiff'
import { useApproveGraph, useDiscardGraph, useGraphDetail, useGraphs } from './queries'

const STATUS_BADGE_CLASS: Record<GraphStatus, string> = {
  builtin: 'border-border-subtle bg-layer-2 text-fg-secondary',
  approved: 'border-success/40 bg-success-bg text-success',
  draft: 'border-info/40 bg-info/15 text-info',
  pending: 'border-warning/40 bg-warning-bg text-warning',
  broken: 'border-danger/40 bg-danger-bg text-danger',
}

/** `/graphs` and `/graphs/$name` (243 D18): list every execution graph with status, diagram, pending diff, and Approve/Discard. */
export function GraphsView({ selectedName }: { selectedName?: string }) {
  const navigate = useNavigate()
  const mobile = useIsMobile()
  const [tagFilter, setTagFilter] = useState<string | null>(null)
  const graphs = useGraphs()
  const list = graphs.data ?? []

  const allTags = useMemo(() => {
    const set = new Set<string>()
    for (const g of list) {
      for (const t of g.for) set.add(t)
    }
    return [...set].sort()
  }, [list])

  const filtered = useMemo(
    () => (tagFilter ? list.filter((g) => g.for.includes(tagFilter)) : list),
    [list, tagFilter],
  )

  const activeName = selectedName ?? (!mobile ? (filtered[0]?.name ?? list[0]?.name ?? null) : null)
  const detail = useGraphDetail(activeName)

  const selectGraph = (name: string | null) => {
    if (name) {
      void navigate({ to: '/graphs/$name', params: { name } })
    } else {
      void navigate({ to: '/graphs' })
    }
  }

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="agents" />
      <SectionRow className="h-auto min-h-11 flex-wrap gap-2 py-1">
        <div className="flex items-center gap-2 text-sm font-medium text-foreground">
          <Workflow className="size-4 text-fg-secondary" aria-hidden />
          <span>Execution graphs</span>
          {graphs.data && <span className="text-xs font-normal text-fg-tertiary tabular-nums">{filtered.length}</span>}
        </div>
        {allTags.length > 0 && (
          <div className="ml-auto flex flex-wrap items-center gap-1" role="group" aria-label="Filter graphs by tag">
            <button
              type="button"
              onClick={() => setTagFilter(null)}
              aria-pressed={tagFilter === null}
              className={cn(
                'rounded-full border px-2 py-0.5 text-xs transition-colors',
                tagFilter === null
                  ? 'border-border-strong bg-layer-2 font-medium text-foreground'
                  : 'border-transparent text-fg-secondary hover:bg-layer-1',
              )}
            >
              All
            </button>
            {allTags.map((tag) => (
              <button
                key={tag}
                type="button"
                onClick={() => setTagFilter(tagFilter === tag ? null : tag)}
                aria-pressed={tagFilter === tag}
                className={cn(
                  'rounded-full border px-2 py-0.5 text-xs transition-colors',
                  tagFilter === tag
                    ? 'border-border-strong bg-layer-2 font-medium text-foreground'
                    : 'border-transparent text-fg-secondary hover:bg-layer-1',
                )}
              >
                {tag}
              </button>
            ))}
          </div>
        )}
      </SectionRow>

      <main className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex w-full max-w-[1200px] flex-col gap-6 p-4 md:flex-row md:items-start">
          <aside
            aria-label="Execution graphs list"
            className="w-full shrink-0 md:sticky md:top-4 md:w-72"
            inert={mobile && activeName !== null ? true : undefined}
          >
            {graphs.isPending && (
              <div className="space-y-2">
                <Skeleton className="h-14 w-full" />
                <Skeleton className="h-14 w-full" />
                <Skeleton className="h-14 w-full" />
              </div>
            )}
            {graphs.isError && (
              <div role="alert" className="rounded-lg border border-danger/40 bg-danger-bg p-3 text-sm text-danger">
                Could not load graphs: {graphs.error.message}
              </div>
            )}
            {!graphs.isPending && !graphs.isError && filtered.length === 0 && (
              <p className="py-4 text-sm text-fg-tertiary">No execution graphs found.</p>
            )}
            {filtered.length > 0 && (
              <ul className="flex flex-col gap-1.5">
                {filtered.map((g) => (
                  <GraphListRow key={g.name} summary={g} active={activeName === g.name} onSelect={() => selectGraph(g.name)} />
                ))}
              </ul>
            )}
          </aside>

          {!mobile && (
            <section aria-label="Graph detail" className="min-w-0 flex-1">
              {activeName === null ? (
                <p className="py-6 text-sm text-fg-tertiary">Select a graph to inspect its stages and transitions.</p>
              ) : (
                <GraphDetailPanel
                  name={activeName}
                  detail={detail.data}
                  isPending={detail.isPending}
                  error={detail.isError ? detail.error.message : null}
                  onDiscarded={(action) => {
                    if (action === 'deleted') selectGraph(null)
                  }}
                />
              )}
            </section>
          )}
        </div>
      </main>

      {mobile && activeName !== null && (
        <MobileScreen
          role="dialog"
          aria-modal="true"
          aria-label={`Graph ${activeName}`}
          onKeyDown={(e) => {
            if (e.key === 'Escape') selectGraph(null)
          }}
        >
          <div className="flex min-h-0 flex-1 flex-col bg-background">
            <div className="flex items-center gap-2 border-b border-border-subtle px-3 py-2">
              <Button variant="ghost" size="sm" className="min-h-11 px-2" onClick={() => selectGraph(null)}>
                <ChevronLeft className="size-4" />
                Graphs
              </Button>
              <span className="truncate font-mono text-sm font-medium">{activeName}</span>
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto p-4">
              <GraphDetailPanel
                name={activeName}
                detail={detail.data}
                isPending={detail.isPending}
                error={detail.isError ? detail.error.message : null}
                onDiscarded={(action) => {
                  if (action === 'deleted') selectGraph(null)
                }}
              />
            </div>
          </div>
        </MobileScreen>
      )}
    </article>
  )
}

function GraphStatusBadge({ summary }: { summary: GraphSummary }) {
  const info = statusInfo(summary)
  return (
    <Badge
      variant="outline"
      data-slot="graph-status"
      data-status={summary.status}
      data-fileable={info.fileable ? 'true' : 'false'}
      className={cn('shrink-0 font-normal', STATUS_BADGE_CLASS[summary.status])}
    >
      {info.label}
    </Badge>
  )
}

function GraphListRow({ summary, active, onSelect }: { summary: GraphSummary; active: boolean; onSelect: () => void }) {
  return (
    <li data-graph-row={summary.name}>
      <button
        type="button"
        aria-current={active ? 'true' : undefined}
        onClick={onSelect}
        className={cn(
          'flex w-full min-w-0 flex-col gap-1 rounded-lg border px-3 py-2.5 text-left transition-colors outline-none focus-visible:ring-2 focus-visible:ring-ring/50 pointer-coarse:min-h-11',
          active ? 'border-border-strong bg-layer-1' : 'border-border-subtle/70 bg-background hover:bg-layer-1',
        )}
      >
        <div className="flex min-w-0 items-center justify-between gap-2">
          <span className="min-w-0 truncate text-sm font-medium text-foreground">{summary.title || summary.name}</span>
          <GraphStatusBadge summary={summary} />
        </div>
        <div className="flex min-w-0 items-center gap-1.5 text-xs text-fg-tertiary">
          <span className="truncate font-mono">{summary.name}</span>
          {summary.proposed_by && <span className="truncate">· by {summary.proposed_by}</span>}
        </div>
        {summary.error ? (
          <p className="line-clamp-2 text-xs text-danger">{summary.error}</p>
        ) : summary.description ? (
          <p className="line-clamp-2 text-xs text-fg-secondary">{summary.description}</p>
        ) : null}
        {summary.for.length > 0 && (
          <div className="mt-0.5 flex flex-wrap gap-1">
            {summary.for.map((tag) => (
              <span key={tag} className="rounded bg-layer-2 px-1.5 py-px text-[10.5px] text-fg-secondary">
                {tag}
              </span>
            ))}
          </div>
        )}
      </button>
    </li>
  )
}

function GraphDetailPanel({
  name,
  detail,
  isPending,
  error,
  onDiscarded,
}: {
  name: string
  detail: GraphDetail | undefined
  isPending: boolean
  error: string | null
  onDiscarded: (action: string) => void
}) {
  const approve = useApproveGraph()
  const discard = useDiscardGraph({
    onSuccess: (res) => onDiscarded(res.action),
  })

  if (isPending && !detail) {
    return (
      <div className="space-y-3">
        <Skeleton className="h-8 w-56" />
        <Skeleton className="h-64 w-full" />
      </div>
    )
  }

  if (error) {
    return (
      <div role="alert" className="rounded-lg border border-danger/40 bg-danger-bg p-4 text-sm text-danger">
        Could not load graph <span className="font-mono">{name}</span>: {error}
      </div>
    )
  }

  if (!detail) return null

  const { summary, graph, pending_diff, latest_approved, version } = detail
  const info = statusInfo(summary)
  const busy = approve.isPending || discard.isPending

  return (
    <div data-slot="graph-detail" data-graph-name={summary.name} className="flex min-w-0 flex-col gap-5">
      {/* Header & actions */}
      <header className="flex flex-wrap items-start justify-between gap-3 border-b border-border-subtle pb-4">
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-base font-semibold text-foreground">{summary.title || summary.name}</h2>
            <span className="font-mono text-xs text-fg-tertiary">{summary.name}</span>
            <GraphStatusBadge summary={summary} />
            <span
              data-slot="graph-fileable"
              className={cn(
                'rounded-full px-2 py-0.5 text-[11px] font-medium',
                info.fileable ? 'bg-success-bg text-success' : 'bg-layer-2 text-fg-tertiary',
              )}
            >
              {info.fileable ? 'Fileable' : 'Not fileable'}
            </span>
          </div>
          {summary.description && <p className="text-sm text-fg-secondary">{summary.description}</p>}
          <div className="flex flex-wrap items-center gap-x-3 gap-y-1 pt-0.5 text-xs text-fg-tertiary">
            {version != null && version > 0 && <span>Active version: v{version}</span>}
            {summary.proposed_by && <span>Proposed by {summary.proposed_by}</span>}
            {latest_approved && (
              <span>
                Latest approved: v{latest_approved.version} by {latest_approved.approved_by}
              </span>
            )}
            {graph?.lock && (
              <span className="inline-flex items-center gap-1">
                <Lock className="size-3" aria-hidden />
                lock: {graph.lock}
              </span>
            )}
            {graph && <span>cleanup: {graph.cleanup ? 'on' : 'off'}</span>}
            {graph?.requires && graph.requires.length > 0 && <span>requires: {graph.requires.join(', ')}</span>}
          </div>
          {summary.for.length > 0 && (
            <div className="flex flex-wrap gap-1 pt-1">
              {summary.for.map((tag) => (
                <Badge key={tag} variant="secondary" className="text-[11px] font-normal">
                  {tag}
                </Badge>
              ))}
            </div>
          )}
        </div>

        {(info.canApprove || info.canDiscard) && (
          <div className="flex shrink-0 items-center gap-2">
            {info.canApprove && (
              <Button
                size="sm"
                disabled={busy}
                onClick={() => approve.mutate(summary.name)}
                className="pointer-coarse:min-h-11"
              >
                <Check />
                Approve
              </Button>
            )}
            {info.canDiscard && (
              <Button
                size="sm"
                variant="outline"
                disabled={busy}
                onClick={() => discard.mutate(summary.name)}
                className="text-danger hover:text-danger pointer-coarse:min-h-11"
              >
                <Trash2 />
                {info.discardLabel}
              </Button>
            )}
          </div>
        )}
      </header>

      {/* Broken file error */}
      {summary.status === 'broken' && summary.error && (
        <div role="alert" className="flex items-start gap-2.5 rounded-lg border border-danger/40 bg-danger-bg p-3 text-sm text-danger">
          <TriangleAlert className="mt-0.5 size-4 shrink-0" aria-hidden />
          <div className="min-w-0 space-y-0.5">
            <p className="font-medium">Graph definition failed validation</p>
            <p className="text-xs wrap-anywhere">{summary.error}</p>
            {latest_approved && (
              <p className="text-xs text-fg-secondary">
                Tasks already pinned to v{latest_approved.version} continue running on that approved version.
              </p>
            )}
          </div>
        </div>
      )}

      {/* Pending edit diff against approved version */}
      {pending_diff && (
        <section aria-label="Pending changes" className="space-y-2">
          <h3 className="text-xs font-semibold tracking-wide text-fg-secondary uppercase">
            Pending edit diff {latest_approved ? `(against v${latest_approved.version})` : '(against built-in)'}
          </h3>
          <PendingDiff diff={pending_diff} />
        </section>
      )}

      {/* Diagram */}
      {graph && (
        <section aria-label="Stages diagram" className="space-y-2">
          <h3 className="text-xs font-semibold tracking-wide text-fg-secondary uppercase">Stages & transitions</h3>
          <GraphDiagram spec={graph} />
        </section>
      )}

      {/* Stage breakdown */}
      {graph && graph.stages.length > 0 && (
        <section aria-label="Stages" className="space-y-2">
          <h3 className="text-xs font-semibold tracking-wide text-fg-secondary uppercase">Stages ({graph.stages.length})</h3>
          <ol className="divide-y divide-border-subtle rounded-lg border border-border-subtle bg-layer-1">
            {graph.stages.map((st) => {
              const act = st.action ? formatAction(st.action) : null
              const tree = formatTree(st.tree)
              return (
                <li key={st.id} className="flex flex-col gap-1.5 px-3 py-2.5 text-sm">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-mono font-semibold text-foreground">{st.id}</span>
                    {graph.start === st.id && <Badge variant="secondary" className="text-[11px]">start</Badge>}
                    {st.role && (
                      <Badge variant="outline" className="text-[11px] font-normal">
                        role: {st.role}
                      </Badge>
                    )}
                    {st.verdict && (
                      <Badge variant="outline" className="border-warning/40 bg-warning-bg text-[11px] font-normal text-warning">
                        verdict
                      </Badge>
                    )}
                    {act && (
                      <Badge variant="outline" className="font-mono text-[11px] font-normal">
                        action: {act.kind}
                      </Badge>
                    )}
                    {st.tools_profile && (
                      <span className="inline-flex items-center gap-1 text-xs text-fg-secondary">
                        <Shield className="size-3" aria-hidden />
                        {st.tools_profile}
                      </span>
                    )}
                    {tree && (
                      <span className="inline-flex items-center gap-1 text-xs text-fg-secondary">
                        <Wrench className="size-3" aria-hidden />
                        {tree}
                      </span>
                    )}
                  </div>
                  {act && (
                    <p className="font-mono text-xs text-fg-secondary">
                      {act.summary}
                      {act.detail && <span className="text-fg-tertiary"> · {act.detail}</span>}
                    </p>
                  )}
                  {st.brief && <p className="whitespace-pre-wrap text-xs text-fg-secondary">{st.brief}</p>}
                  {st.next.length > 0 && (
                    <div className="flex flex-wrap gap-1.5 pt-0.5 text-xs">
                      {st.next.map((tr, i) => (
                        <span
                          key={`${st.id}-${tr.to}-${i}`}
                          className="rounded border border-border-subtle bg-background px-1.5 py-0.5 font-mono text-[11px] text-fg-secondary"
                        >
                          {formatTransitionLabel(tr)} → <span className="font-medium text-foreground">{tr.to}</span>
                        </span>
                      ))}
                    </div>
                  )}
                </li>
              )
            })}
          </ol>
        </section>
      )}

      {/* Parameters */}
      {graph && Object.keys(graph.params).length > 0 && (
        <section aria-label="Parameters" className="space-y-2">
          <h3 className="text-xs font-semibold tracking-wide text-fg-secondary uppercase">Filing parameters</h3>
          <dl className="divide-y divide-border-subtle rounded-lg border border-border-subtle bg-layer-1 text-xs">
            {Object.entries(graph.params).map(([key, param]) => (
              <div key={key} className="flex flex-wrap items-baseline gap-x-3 gap-y-1 px-3 py-2">
                <dt className="font-mono font-medium text-foreground">{key}</dt>
                <dd className="flex flex-wrap items-center gap-2 text-fg-secondary">
                  {param.required && <Badge variant="outline" className="text-[10.5px]">required</Badge>}
                  {param.default != null && (
                    <span>
                      default: <code className="font-mono text-foreground">{param.default}</code>
                    </span>
                  )}
                  {param.pattern && (
                    <span className="text-fg-tertiary">
                      pattern: <code className="font-mono">{param.pattern}</code>
                    </span>
                  )}
                  {param.description && <span>{param.description}</span>}
                </dd>
              </div>
            ))}
          </dl>
        </section>
      )}

      {/* Body prose */}
      {graph?.body && graph.body.trim().length > 0 && (
        <section aria-label="Guidance" className="space-y-1.5">
          <h3 className="text-xs font-semibold tracking-wide text-fg-secondary uppercase">When to pick this graph</h3>
          <p className="whitespace-pre-wrap text-sm text-fg-secondary">{graph.body.trim()}</p>
        </section>
      )}

      {/* Raw source */}
      {detail.text && (
        <details className="rounded-lg border border-border-subtle bg-layer-1">
          <summary className="cursor-pointer px-3 py-2 text-xs font-medium text-fg-secondary select-none hover:text-foreground">
            Definition file ({summary.name}.md)
          </summary>
          {/* YAML front matter through the shared shiki (`cells/CodeTokens`, the chat-cell highlighter): plain text
              until its grammar loads, then the editor's colours, with the file's own text as the fallback. */}
          <pre
            data-slot="graph-source"
            className="overflow-x-auto border-t border-border-subtle p-3 font-mono text-xs leading-5 text-fg-secondary"
          >
            <CodeTokens code={detail.text} lang="yaml" />
          </pre>
        </details>
      )}
    </div>
  )
}
