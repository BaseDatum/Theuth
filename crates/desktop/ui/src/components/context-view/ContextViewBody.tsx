import { useQuery } from '@tanstack/react-query'
import { ChevronsDownUp, ChevronsUpDown, Code2, RefreshCw } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '@/components/ui/button'
import { CopyButton } from '@/components/ui/copy-button'
import { Skeleton } from '@/components/ui/skeleton'
import { Switch } from '@/components/ui/switch'
import { queryKeys, useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import { BlockCard } from './BlockCard'
import {
  type ContextViewData,
  FILTER_GROUPS,
  filterBlocks,
  type FilterGroupId,
  formatGlobalRawContext,
  KIND_STYLE,
} from './model'
import { WindowBar } from './WindowBar'

export const CONTEXT_VIEW_NOTE = 'What the model sees on the next turn, block by block in request order.'

export type ContextViewBodyProps = {
  session: string
  className?: string
  /** Optional static data for tests or preview fixtures (bypasses RPC fetch). */
  dataOverride?: ContextViewData
}

/**
 * Model's-eye Context View: whole-window fill bar, category filters, global Raw switch,
 * and one colour-coded card per block (system prompt sections, grouped tool definitions,
 * ledger, log markers, knowledge hints, messages, tool calls/results, attachments, pins/trims).
 */
export function ContextViewBody({ session, className, dataOverride }: ContextViewBodyProps) {
  const canQuery = useQuerySupport(['session_context_view'])
  const api = dataOverride ? null : useApi()

  const query = useQuery<ContextViewData>({
    queryKey: queryKeys.contextView(session),
    queryFn: () => api!.session_context_view(session),
    enabled: !dataOverride && canQuery && !!session,
  })

  const data = dataOverride ?? query.data
  const isLoading = !dataOverride && query.isLoading
  const error = !dataOverride ? query.error : null

  const [filter, setFilter] = useState<FilterGroupId>('all')
  const [globalRaw, setGlobalRaw] = useState(false)
  const [expandSignal, setExpandSignal] = useState<{ expanded: boolean; rev: number }>({
    expanded: false,
    rev: 0,
  })

  const groupCounts = useMemo(() => {
    const counts: Record<FilterGroupId, number> = {
      all: data?.blocks.length ?? 0,
      system: 0,
      tools: 0,
      memory: 0,
      conversation: 0,
      attachments: 0,
    }
    if (!data) return counts
    for (const b of data.blocks) {
      counts[KIND_STYLE[b.kind].filterGroup]++
    }
    return counts
  }, [data])

  const visibleBlocks = useMemo(
    () => (data ? filterBlocks(data.blocks, filter) : []),
    [data, filter],
  )

  const globalRawText = useMemo(
    () => (data && globalRaw ? formatGlobalRawContext(data) : ''),
    [data, globalRaw],
  )

  if (!dataOverride && !canQuery) {
    return (
      <div className={cn('mx-4 mb-4 rounded-xl border border-border-subtle bg-layer-1 p-4 text-xs text-fg-secondary', className)}>
        This engine does not expose <code className="font-mono">session_context_view</code> yet. Update the engine to inspect context blocks.
      </div>
    )
  }

  if (error) {
    return (
      <div className={cn('mx-4 mb-4 rounded-xl border border-danger-border bg-danger-bg p-4 text-xs text-danger', className)}>
        {error instanceof Error ? error.message : String(error)}
      </div>
    )
  }

  if (isLoading || !data) {
    return (
      <div className={cn('flex flex-col gap-3 px-4 pb-4', className)}>
        <Skeleton className="h-24 w-full rounded-xl" />
        <Skeleton className="h-20 w-full rounded-xl" />
        <Skeleton className="h-20 w-full rounded-xl" />
      </div>
    )
  }

  return (
    <div
      data-context-view=""
      className={cn('flex min-h-0 min-w-0 w-full flex-1 flex-col gap-3 overflow-hidden px-3 pb-3 sm:px-4 sm:pb-4', className)}
    >
      {/* Whole-window fill bar */}
      <WindowBar
        blocks={data.blocks}
        estimatedTokens={data.estimated_tokens}
        windowTokens={data.window_tokens}
        cachedTokens={data.cached_tokens}
        freshTokens={data.fresh_tokens}
        totalBytes={data.total_bytes}
        cacheWarm={data.cache_warm}
        lastInputTokens={data.last_input_tokens}
        lastCacheReadTokens={data.last_cache_read_tokens}
      />

      {/* Session & model metadata + controls toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-fg-tertiary">
          <span className="rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5 font-mono text-fg-secondary">
            {data.model || 'default'}
          </span>
          <span className="rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5">
            {data.memory_mode}
          </span>
          <span className="hidden sm:inline rounded-md border border-border-subtle bg-layer-1 px-2 py-0.5">
            {data.live ? 'live' : 'stored'}
          </span>
          <span className="hidden sm:inline font-mono">
            {data.bytes_per_token.toFixed(2)} B/tok
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {!globalRaw && (
            <>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-7 gap-1 px-2 text-[11px]"
                title="Expand all cards"
                onClick={() => setExpandSignal((s) => ({ expanded: true, rev: s.rev + 1 }))}
              >
                <ChevronsUpDown className="size-3" aria-hidden="true" />
                <span className="hidden sm:inline">Expand</span>
              </Button>
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-7 gap-1 px-2 text-[11px]"
                title="Collapse all cards"
                onClick={() => setExpandSignal((s) => ({ expanded: false, rev: s.rev + 1 }))}
              >
                <ChevronsDownUp className="size-3" aria-hidden="true" />
                <span className="hidden sm:inline">Collapse</span>
              </Button>
            </>
          )}

          {!dataOverride && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="h-7 px-2 text-[11px]"
              aria-label="Refresh context view"
              title="Refresh"
              disabled={query.isFetching}
              onClick={() => void query.refetch()}
            >
              <RefreshCw className={cn('size-3', query.isFetching && 'animate-spin')} aria-hidden="true" />
            </Button>
          )}

          {/* Global Raw switch */}
          <label
            className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-md border border-border-subtle bg-layer-1 px-2 text-xs text-fg-secondary hover:border-border-strong"
            title="Toggle between block cards and exact raw JSON/text"
          >
            <Code2 className="size-3.5 text-fg-tertiary" aria-hidden="true" />
            <span className="font-medium">Raw</span>
            <Switch
              size="sm"
              checked={globalRaw}
              aria-label="Global raw context view"
              data-global-raw-switch=""
              onCheckedChange={setGlobalRaw}
            />
          </label>
        </div>
      </div>

      {data.external_harness && (
        <div className="rounded-lg border border-warning-border/40 bg-warning-bg px-3 py-2 text-xs text-warning">
          This session runs in the external harness <span className="font-mono font-medium">{data.external_harness}</span>, which owns its internal prompt and compaction. Below is the stored transcript snapshot.
        </div>
      )}

      {/* Filter pills (hidden in global Raw mode) */}
      {!globalRaw && (
        <div className="flex flex-wrap items-center gap-1.5" role="tablist" aria-label="Filter context blocks">
          {FILTER_GROUPS.map((g) => {
            const count = groupCounts[g.id]
            if (g.id !== 'all' && count === 0) return null
            const active = filter === g.id
            return (
              <button
                key={g.id}
                type="button"
                role="tab"
                aria-selected={active}
                data-filter-chip={g.id}
                onClick={() => setFilter(g.id)}
                className={cn(
                  'inline-flex items-center gap-1 rounded-full border px-2.5 py-1 text-[11px] font-medium transition-colors',
                  active
                    ? 'border-fg-accent bg-layer-2 text-foreground'
                    : 'border-border-subtle bg-layer-1 text-fg-secondary hover:border-border-strong hover:text-foreground',
                )}
              >
                <span>{g.label}</span>
                <span className="font-mono text-[10px] text-fg-tertiary tabular-nums">{count}</span>
              </button>
            )
          })}
        </div>
      )}

      {/* Main scrollable area: Global Raw JSON OR ordered BlockCards */}
      {globalRaw ? (
        <div className="relative min-h-0 flex-1 overflow-auto rounded-xl border border-border-subtle bg-layer-1">
          <div className="sticky top-2 right-2 z-10 float-right mr-2 mt-2 flex items-center gap-1">
            <span className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[10px] text-fg-tertiary">
              JSON
            </span>
            <CopyButton text={globalRawText} label="Copy raw context JSON" className="size-7 bg-layer-1/90" />
          </div>
          <pre
            data-global-raw-output=""
            className="p-3.5 font-mono text-[11px] leading-5 text-foreground whitespace-pre-wrap break-words"
          >
            {globalRawText}
          </pre>
        </div>
      ) : (
        <div
          data-context-card-list=""
          className="min-h-0 flex-1 space-y-2.5 overflow-y-auto pr-0.5"
        >
          {visibleBlocks.length === 0 ? (
            <div className="rounded-xl border border-border-subtle bg-layer-1 p-6 text-center text-xs text-fg-tertiary">
              No blocks in this category.
            </div>
          ) : (
            visibleBlocks.map((block) => (
              <BlockCard
                key={block.id}
                block={block}
                expandSignal={expandSignal}
                globalRaw={false}
              />
            ))
          )}
        </div>
      )}
    </div>
  )
}
