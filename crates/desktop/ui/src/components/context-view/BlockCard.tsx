import { ChevronDown, ChevronLeft, ChevronRight, Code2, Pin, Scissors } from 'lucide-react'
import { useMemo, useState } from 'react'
import { Button } from '@/components/ui/button'
import { CopyButton } from '@/components/ui/copy-button'
import { Switch } from '@/components/ui/switch'
import { cn } from '@/lib/utils'
import {
  chipStyle,
  type ContextBlock,
  formatBytes,
  formatEnteredAt,
  formatShare,
  formatTokens,
  isCollapsible,
  KIND_STYLE,
  paginateText,
  previewText,
  promptSectionChip,
  railColor,
} from './model'

export type BlockCardProps = {
  block: ContextBlock
  /** When true, uses Prompt View sub-category chips (Core, prompt.md, Skills, Plugin, Runtime, Guidance). */
  promptMode?: boolean
  /** Controlled default expansion state (cards start collapsed when long unless forced open). */
  defaultExpanded?: boolean
  /** Optional external override from an Expand/Collapse All button (changes trigger sync). */
  expandSignal?: { expanded: boolean; rev: number }
  /** Global raw state; per-card raw switch overrides or combines cleanly. */
  globalRaw?: boolean
}

export function BlockCard({
  block,
  promptMode = false,
  defaultExpanded,
  expandSignal,
  globalRaw = false,
}: BlockCardProps) {
  const kindMeta = KIND_STYLE[block.kind]
  const chip = promptMode && block.kind === 'system_section'
    ? promptSectionChip(block.section_id)
    : { label: kindMeta.label, token: kindMeta.token }

  const [localRaw, setLocalRaw] = useState(false)
  const showRaw = globalRaw || localRaw

  const activeText = showRaw ? block.raw : block.content
  const collapsible = isCollapsible(activeText)

  // Track user toggle alongside external expand/collapse-all signal.
  const [expandedState, setExpandedState] = useState<{ open: boolean; rev: number }>({
    open: defaultExpanded ?? !collapsible,
    rev: expandSignal?.rev ?? 0,
  })
  const expanded =
    expandSignal && expandSignal.rev !== expandedState.rev
      ? expandSignal.expanded
      : expandedState.open
  const setExpanded = (open: boolean) =>
    setExpandedState({ open, rev: expandSignal?.rev ?? 0 })

  const [pageIndex, setPageIndex] = useState(0)
  const [showAllPages, setShowAllPages] = useState(false)

  const pages = useMemo(() => paginateText(activeText), [activeText])
  const safePage = Math.min(pageIndex, Math.max(0, pages.length - 1))
  const isPaged = expanded && pages.length > 1 && !showAllPages

  const displayedText = !expanded && collapsible
    ? previewText(activeText)
    : isPaged
      ? pages[safePage]!
      : activeText

  const enteredLabel = formatEnteredAt(block.entered_at)
  const isCached = block.cache === 'cached'
  const isPinned = block.mark === 'pin'
  const isTrimmed = block.mark === 'trim'

  return (
    <article
      data-context-card=""
      data-block-id={block.id}
      data-block-kind={block.kind}
      data-block-cache={block.cache}
      data-block-raw={showRaw ? 'true' : 'false'}
      className="group relative shrink-0 overflow-hidden rounded-xl border border-border-subtle bg-layer-1 transition-colors hover:border-border-strong"
      style={{
        borderLeftWidth: '3px',
        borderLeftColor: railColor(chip.token),
      }}
    >
      {/* Card Header — stacks cleanly into 2 rows on narrow/phone widths, 1 row on desktop */}
      <div className="flex flex-col gap-1.5 px-3 py-2.5 sm:flex-row sm:items-center sm:gap-x-2">
        <button
          type="button"
          onClick={() => setExpanded(!expanded)}
          aria-expanded={expanded}
          data-card-toggle=""
          className="flex min-w-0 w-full sm:w-auto sm:flex-1 items-center gap-2 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring rounded-md"
        >
          <ChevronDown
            className={cn(
              'size-3.5 shrink-0 text-fg-tertiary transition-transform duration-150',
              !expanded && '-rotate-90',
            )}
            aria-hidden="true"
          />

          {/* Kind chip coloured strictly from theme tokens */}
          <span
            data-kind-chip=""
            style={chipStyle(chip.token)}
            className="inline-flex shrink-0 items-center rounded-full border px-2 py-0.5 text-[11px] font-medium leading-none"
          >
            {chip.label}
          </span>

          {/* Title & optional subtitle */}
          <span className="min-w-0 flex-1 truncate">
            <span className="text-xs font-medium text-foreground">{block.label}</span>
            {block.subtitle && (
              <span className="ml-1.5 hidden sm:inline font-mono text-[11px] text-fg-tertiary">
                {block.subtitle}
              </span>
            )}
          </span>
        </button>

        {/* Badges: pin/trim, cached/fresh, tokens, per-card Raw switch */}
        <div className="flex flex-wrap items-center gap-1.5 sm:gap-2 shrink-0">
          {isPinned && (
            <span
              data-mark-badge="pin"
              style={chipStyle('--share-amber')}
              title={block.mark_reason ? `Pinned: ${block.mark_reason}` : 'Pinned verbatim'}
              className="inline-flex items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] font-medium leading-none"
            >
              <Pin className="size-2.5" aria-hidden="true" />
              Pin
            </span>
          )}
          {isTrimmed && (
            <span
              data-mark-badge="trim"
              style={chipStyle('--status-danger-fg')}
              title={
                block.mark_reason
                  ? `${block.mark_applied ? 'Trimmed' : 'Marked for trim'}: ${block.mark_reason}`
                  : block.mark_applied
                    ? 'Trimmed to stub'
                    : 'Marked for trim at next boundary'
              }
              className="inline-flex items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] font-medium leading-none"
            >
              <Scissors className="size-2.5" aria-hidden="true" />
              {block.mark_applied ? 'Trimmed' : 'Trim'}
            </span>
          )}

          {/* Cache state pill */}
          <span
            data-cache-badge={block.cache}
            title={block.cache_note ?? (isCached ? 'Served from warm prompt cache' : 'Fresh uncached tokens')}
            style={chipStyle(isCached ? '--status-success-fg' : '--fg-accent')}
            className="inline-flex items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] font-medium leading-none"
          >
            <span
              className="size-1.5 rounded-full"
              style={{
                backgroundColor: isCached ? 'var(--status-success-fg)' : 'var(--fg-accent)',
              }}
            />
            {isCached ? 'Cached' : 'Fresh'}
          </span>

          {/* Token & share pill */}
          <span
            data-token-count=""
            className="font-mono text-[11px] font-medium text-fg-secondary tabular-nums"
            title={`${block.tokens.toLocaleString()} tokens · ${formatBytes(block.bytes)}${block.flat_tokens ? ` (includes ${block.flat_tokens} flat media tokens)` : ''} · ${formatShare(block.window_share)} of window`}
          >
            {formatTokens(block.tokens)} tok
            {block.window_share > 0 && (
              <span className="ml-1 text-fg-tertiary">({formatShare(block.window_share)})</span>
            )}
          </span>

          {/* Per-card Raw switch */}
          <label
            className="inline-flex cursor-pointer items-center gap-1 rounded-md border border-border-subtle bg-background px-1.5 py-0.5 text-[10px] text-fg-secondary hover:border-border-strong"
            onClick={(e) => e.stopPropagation()}
            title={
              globalRaw
                ? 'Global Raw mode is active'
                : showRaw
                  ? 'Viewing exact raw text/JSON'
                  : 'Switch to exact raw text/JSON'
            }
          >
            <Code2 className="size-2.5 text-fg-tertiary" aria-hidden="true" />
            <span>Raw</span>
            <Switch
              size="sm"
              checked={showRaw}
              disabled={globalRaw}
              aria-label={`Raw view for ${block.label}`}
              data-card-raw-switch=""
              onCheckedChange={(checked) => {
                setLocalRaw(checked)
                setPageIndex(0)
                setShowAllPages(false)
              }}
            />
          </label>
        </div>
      </div>

      {/* Mobile subtitle + metadata strip when collapsed or open */}
      {(block.subtitle || enteredLabel || block.bytes > 0 || block.mark_reason) && (
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-0.5 border-t border-border-subtle/60 bg-background/40 px-3 py-1 text-[11px] text-fg-tertiary">
          {block.subtitle && (
            <span className="sm:hidden font-mono truncate max-w-[60vw]">{block.subtitle}</span>
          )}
          <span>{formatBytes(block.bytes)}</span>
          {block.cache_note && <span>· {block.cache_note}</span>}
          {enteredLabel && (
            <span title={block.entered_at ?? undefined}>· entered {enteredLabel}</span>
          )}
          {block.mark_reason && (
            <span className="truncate">
              · {isPinned ? 'pin' : 'trim'}: {block.mark_reason}
            </span>
          )}
        </div>
      )}

      {/* Body area */}
      <div className="border-t border-border-subtle/70 px-3 py-2.5">
        <div className="relative">
          {expanded && (
            <div className="absolute top-0 right-0 z-10 flex items-center gap-1">
              {showRaw && block.raw_is_json && (
                <span className="rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[10px] text-fg-tertiary">
                  JSON
                </span>
              )}
              <CopyButton
                text={activeText}
                label={`Copy ${block.label}`}
                className="size-6 bg-layer-1/90 hover:bg-layer-2"
              />
            </div>
          )}

          {showRaw ? (
            <pre
              data-card-body="raw"
              className="overflow-x-auto rounded-lg bg-layer-2/70 p-2.5 pr-9 font-mono text-[11px] leading-5 text-foreground whitespace-pre-wrap break-words"
            >
              {displayedText}
            </pre>
          ) : (
            <div
              data-card-body="formatted"
              onClick={() => {
                if (!expanded && collapsible) setExpanded(true)
              }}
              className={cn(
                'text-xs leading-5 text-foreground whitespace-pre-wrap break-words pr-8',
                !expanded && collapsible && 'cursor-pointer text-fg-secondary',
              )}
            >
              {displayedText}
            </div>
          )}
        </div>

        {/* Footer controls: Expand / Collapse + Paging for very long blocks */}
        {(collapsible || pages.length > 1) && (
          <div className="mt-2 flex flex-wrap items-center justify-between gap-2 pt-1.5 border-t border-border-subtle/50">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-6 px-2 text-[11px] text-fg-accent hover:text-fg-accent-hover"
              data-card-expand-btn=""
              onClick={() => {
                setExpanded(!expanded)
                if (expanded) {
                  setPageIndex(0)
                  setShowAllPages(false)
                }
              }}
            >
              {expanded
                ? 'Collapse'
                : `Show full content (${activeText.length.toLocaleString()} chars)`}
            </Button>

            {expanded && pages.length > 1 && (
              <div className="flex items-center gap-1 text-[11px] text-fg-tertiary" data-card-pager="">
                {!showAllPages ? (
                  <>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-6 px-1.5"
                      disabled={safePage === 0}
                      aria-label="Previous page"
                      onClick={() => setPageIndex((p) => Math.max(0, p - 1))}
                    >
                      <ChevronLeft className="size-3" />
                    </Button>
                    <span className="px-1 font-mono tabular-nums">
                      Page {safePage + 1} / {pages.length}
                    </span>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="h-6 px-1.5"
                      disabled={safePage >= pages.length - 1}
                      aria-label="Next page"
                      onClick={() => setPageIndex((p) => Math.min(pages.length - 1, p + 1))}
                    >
                      <ChevronRight className="size-3" />
                    </Button>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      className="h-6 px-2 text-[11px]"
                      onClick={() => setShowAllPages(true)}
                    >
                      All
                    </Button>
                  </>
                ) : (
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    className="h-6 px-2 text-[11px]"
                    onClick={() => {
                      setShowAllPages(false)
                      setPageIndex(0)
                    }}
                  >
                    Paginate ({pages.length} pages)
                  </Button>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </article>
  )
}
