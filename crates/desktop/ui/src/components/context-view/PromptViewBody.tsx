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
  type ContextBlock,
  type ContextViewData,
  formatBytes,
  formatShare,
  formatTokens,
  parseRawPromptToBlocks,
} from './model'

export const PROMPT_VIEW_NOTE = 'What the model sees at the top of this session, section by section.'

export type PromptViewBodyProps = {
  session: string
  className?: string
  /** Optional static data for tests or preview fixtures (bypasses RPC fetch). */
  dataOverride?: ContextViewData
}

/**
 * Rebuilt System Prompt view using the exact same card UX as Context View:
 * one theme-coloured card per system prompt section (Core, prompt.md, Skills,
 * Plugin prompts, Guidance, Runtime index, Memory docs), with per-card and
 * global Raw switches. Falls back cleanly to `get_prompt` on older engines.
 */
export function PromptViewBody({ session, className, dataOverride }: PromptViewBodyProps) {
  const canContextView = useQuerySupport(['session_context_view'])
  const canGetPrompt = useQuerySupport(['get_prompt'])
  const api = dataOverride ? null : useApi()

  const ctxQuery = useQuery<ContextViewData>({
    queryKey: queryKeys.contextView(session),
    queryFn: () => api!.session_context_view(session),
    enabled: !dataOverride && canContextView && !!session,
  })

  const fallbackQuery = useQuery<string>({
    queryKey: queryKeys.prompt(session),
    queryFn: () => api!.get_prompt(session),
    enabled: !dataOverride && !canContextView && canGetPrompt && !!session,
  })

  const ctxData = dataOverride ?? ctxQuery.data
  const rawPrompt = ctxData?.raw_system_prompt ?? fallbackQuery.data ?? ''
  const isLoading = !dataOverride && (canContextView ? ctxQuery.isLoading : fallbackQuery.isLoading)
  const error = !dataOverride ? (canContextView ? ctxQuery.error : fallbackQuery.error) : null

  const [globalRaw, setGlobalRaw] = useState(false)
  const [expandSignal, setExpandSignal] = useState<{ expanded: boolean; rev: number }>({
    expanded: false,
    rev: 0,
  })

  const sections: ContextBlock[] = useMemo(() => {
    if (ctxData) {
      return ctxData.blocks.filter((b) => b.kind === 'system_section')
    }
    if (fallbackQuery.data) {
      return parseRawPromptToBlocks(fallbackQuery.data)
    }
    return []
  }, [ctxData, fallbackQuery.data])

  const totals = useMemo(() => {
    let tokens = 0
    let bytes = 0
    for (const s of sections) {
      tokens += s.tokens
      bytes += s.bytes
    }
    const windowTokens = ctxData?.window_tokens ?? 0
    return {
      tokens,
      bytes,
      windowShare: windowTokens > 0 ? tokens / windowTokens : 0,
      cacheWarm: ctxData?.cache_warm ?? false,
    }
  }, [sections, ctxData])

  if (error) {
    return (
      <div className={cn('mx-4 mb-4 rounded-xl border border-danger-border bg-danger-bg p-4 text-xs text-danger', className)}>
        {error instanceof Error ? error.message : String(error)}
      </div>
    )
  }

  if (isLoading) {
    return (
      <div className={cn('flex flex-col gap-3 px-4 pb-4', className)}>
        <Skeleton className="h-12 w-full rounded-xl" />
        <Skeleton className="h-24 w-full rounded-xl" />
        <Skeleton className="h-24 w-full rounded-xl" />
      </div>
    )
  }

  return (
    <div
      data-prompt-view=""
      className={cn('flex min-h-0 min-w-0 w-full flex-1 flex-col gap-3 overflow-hidden px-3 pb-3 sm:px-4 sm:pb-4', className)}
    >
      {/* Summary & controls strip */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border-subtle bg-layer-1 px-3 py-2.5 shadow-xs">
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-xs">
          <span className="font-mono font-semibold text-foreground tabular-nums">
            {formatTokens(totals.tokens)} tok
          </span>
          <span className="text-fg-tertiary">
            · {formatBytes(totals.bytes)} · {sections.length} {sections.length === 1 ? 'section' : 'sections'}
          </span>
          {totals.windowShare > 0 && (
            <span className="text-fg-tertiary">({formatShare(totals.windowShare)} of window)</span>
          )}
          <span
            className="inline-flex items-center gap-1 rounded-full border border-border-subtle bg-background px-2 py-0.5 text-[10px] font-medium text-fg-secondary"
          >
            <span
              className="size-1.5 rounded-full"
              style={{
                backgroundColor: totals.cacheWarm ? 'var(--status-success-fg)' : 'var(--fg-accent)',
              }}
            />
            {totals.cacheWarm ? 'Cached' : 'Fresh'}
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
                title="Expand all sections"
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
                title="Collapse all sections"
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
              aria-label="Refresh system prompt"
              title="Refresh"
              disabled={ctxQuery.isFetching || fallbackQuery.isFetching}
              onClick={() => void (canContextView ? ctxQuery.refetch() : fallbackQuery.refetch())}
            >
              <RefreshCw
                className={cn('size-3', (ctxQuery.isFetching || fallbackQuery.isFetching) && 'animate-spin')}
                aria-hidden="true"
              />
            </Button>
          )}

          {/* Global Raw switch */}
          <label
            className="inline-flex h-7 cursor-pointer items-center gap-1.5 rounded-md border border-border-subtle bg-background px-2 text-xs text-fg-secondary hover:border-border-strong"
            title="Toggle between section cards and exact raw system prompt text"
          >
            <Code2 className="size-3.5 text-fg-tertiary" aria-hidden="true" />
            <span className="font-medium">Raw</span>
            <Switch
              size="sm"
              checked={globalRaw}
              aria-label="Global raw system prompt"
              data-global-raw-switch=""
              onCheckedChange={setGlobalRaw}
            />
          </label>
        </div>
      </div>

      {/* Body: exact raw system prompt OR one card per prompt section */}
      {globalRaw ? (
        <div className="relative min-h-0 flex-1 overflow-auto rounded-xl border border-border-subtle bg-layer-1">
          <div className="sticky top-2 right-2 z-10 float-right mr-2 mt-2">
            <CopyButton text={rawPrompt} label="Copy raw system prompt" className="size-7 bg-layer-1/90" />
          </div>
          <pre
            data-global-raw-output=""
            className="p-3.5 font-mono text-xs leading-5 text-foreground whitespace-pre-wrap break-words"
          >
            {rawPrompt || '(empty system prompt)'}
          </pre>
        </div>
      ) : (
        <div
          data-prompt-card-list=""
          className="min-h-0 flex-1 space-y-2.5 overflow-y-auto pr-0.5"
        >
          {sections.length === 0 ? (
            <div className="rounded-xl border border-border-subtle bg-layer-1 p-6 text-center text-xs text-fg-tertiary">
              No system prompt sections loaded.
            </div>
          ) : (
            sections.map((section) => (
              <BlockCard
                key={section.id}
                block={section}
                promptMode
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
