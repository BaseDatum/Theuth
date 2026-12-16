import { cn } from '@/lib/utils'
import {
  buildWindowSegments,
  type ContextBlock,
  formatBytes,
  formatShare,
  formatTokens,
} from './model'

export type WindowBarProps = {
  blocks: readonly ContextBlock[]
  estimatedTokens: number
  windowTokens: number
  cachedTokens: number
  freshTokens: number
  totalBytes: number
  cacheWarm: boolean
  lastInputTokens?: number | null
  lastCacheReadTokens?: number | null
  className?: string
}

/**
 * Whole-window context fill bar rendered at the top of the Context View:
 * segmented by block family using theme tokens only, with fill %, cached vs fresh split,
 * and last provider input token bill when available.
 */
export function WindowBar({
  blocks,
  estimatedTokens,
  windowTokens,
  cachedTokens,
  freshTokens,
  totalBytes,
  cacheWarm,
  lastInputTokens,
  lastCacheReadTokens,
  className,
}: WindowBarProps) {
  const segments = buildWindowSegments(blocks, windowTokens)
  const fillShare = windowTokens > 0 ? estimatedTokens / windowTokens : 0
  const fillPct = Math.min(100, fillShare * 100)
  const highFill = fillShare >= 0.85

  return (
    <div
      data-context-window-bar=""
      className={cn(
        'shrink-0 rounded-xl border border-border-subtle bg-layer-1 p-3 shadow-xs',
        className,
      )}
    >
      <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-1">
        <div className="flex flex-wrap items-baseline gap-2">
          <span
            className={cn(
              'font-mono text-sm font-semibold tabular-nums',
              highFill ? 'text-danger' : 'text-foreground',
            )}
          >
            {formatTokens(estimatedTokens)}
          </span>
          <span className="text-xs text-fg-tertiary">
            / {formatTokens(windowTokens)} tokens ({formatShare(fillShare)})
          </span>
          <span className="text-[11px] text-fg-tertiary">· {formatBytes(totalBytes)}</span>
        </div>

        <div className="flex flex-wrap items-center gap-2 text-[11px]">
          <span
            className="inline-flex items-center gap-1 rounded-full border border-border-subtle bg-background px-2 py-0.5 text-fg-secondary"
            title={cacheWarm ? 'Prompt cache is warm' : 'Prompt cache is cold or not yet seeded'}
          >
            <span
              className="size-1.5 rounded-full"
              style={{
                backgroundColor: cacheWarm ? 'var(--status-success-fg)' : 'var(--fg-tertiary)',
              }}
            />
            <span className="font-mono tabular-nums">{formatTokens(cachedTokens)}</span>
            <span className="text-fg-tertiary">cached</span>
          </span>
          <span className="inline-flex items-center gap-1 rounded-full border border-border-subtle bg-background px-2 py-0.5 text-fg-secondary">
            <span
              className="size-1.5 rounded-full"
              style={{ backgroundColor: 'var(--fg-accent)' }}
            />
            <span className="font-mono tabular-nums">{formatTokens(freshTokens)}</span>
            <span className="text-fg-tertiary">fresh</span>
          </span>
          {typeof lastInputTokens === 'number' && lastInputTokens > 0 && (
            <span
              className="hidden sm:inline-flex items-center gap-1 rounded-full border border-border-subtle bg-background px-2 py-0.5 text-fg-tertiary"
              title="Last billed input tokens reported by the model provider"
            >
              Last bill:
              <span className="font-mono text-fg-secondary tabular-nums">
                {formatTokens(lastInputTokens)}
              </span>
              {typeof lastCacheReadTokens === 'number' && lastCacheReadTokens > 0 && (
                <span>({formatTokens(lastCacheReadTokens)} hit)</span>
              )}
            </span>
          )}
        </div>
      </div>

      {/* Segmented fill bar */}
      <div
        role="progressbar"
        aria-label="Context window fill"
        aria-valuenow={Math.round(fillPct)}
        aria-valuemin={0}
        aria-valuemax={100}
        className="mt-2.5 flex h-2.5 w-full overflow-hidden rounded-full bg-layer-2"
      >
        {segments.map((seg) => (
          <div
            key={seg.id}
            data-window-segment={seg.id}
            style={{
              width: `${Math.max(seg.pct, 0.6)}%`,
              backgroundColor: `var(${seg.token})`,
            }}
            className="h-full border-r border-background/60 last:border-r-0 transition-[width] duration-200"
            title={`${seg.label}: ${formatTokens(seg.tokens)} tokens (${formatShare(seg.tokens / Math.max(windowTokens, 1))})`}
          />
        ))}
      </div>

      {/* Compact legend */}
      {segments.length > 0 && (
        <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-fg-secondary">
          {segments.map((seg) => (
            <span key={seg.id} className="inline-flex items-center gap-1.5">
              <span
                className="size-2 shrink-0 rounded-xs"
                style={{ backgroundColor: `var(${seg.token})` }}
              />
              <span>{seg.label}</span>
              <span className="font-mono text-fg-tertiary tabular-nums">
                {formatTokens(seg.tokens)}
              </span>
            </span>
          ))}
        </div>
      )}
    </div>
  )
}
