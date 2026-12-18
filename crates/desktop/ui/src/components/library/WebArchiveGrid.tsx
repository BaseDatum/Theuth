import { Lock } from 'lucide-react'
import { cn } from '@/lib/utils'
import {
  formatArchiveDate,
  isFormatUsable,
  siteBadgeColor,
  siteInitial,
  type WebArchiveListItem,
} from '@/components/webarchive/types'

function CardStatusBadge({ item }: { item: WebArchiveListItem }) {
  if (item.status === 'pending' || item.status === 'capturing') {
    return (
      <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-info-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-info-fg)] uppercase backdrop-blur-xs">
        capturing
      </span>
    )
  }
  if (item.status === 'failed') {
    const needsLogin = (item.why ?? '').toLowerCase().includes('login')
    return (
      <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-danger-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-danger-fg)] uppercase backdrop-blur-xs">
        {needsLogin ? 'needs sign-in' : 'failed'}
      </span>
    )
  }
  if (item.status === 'partial') {
    return (
      <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-warning-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-warning-fg)] uppercase backdrop-blur-xs">
        partial
      </span>
    )
  }
  return (
    <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-success-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-success-fg)] uppercase backdrop-blur-xs">
      preserved
    </span>
  )
}

/**
 * Responsive thumbnail card grid for Library `type:archive` (design doc 252 §8.3–§8.4).
 * 1 column on iPhone (390 px), 2–3 columns on iPad, 4 columns on desktop.
 */
export function WebArchiveGrid({
  items,
  thumbUrls,
  onOpen,
  onSelectTag,
}: {
  items: readonly WebArchiveListItem[]
  thumbUrls?: Readonly<Record<string, string>>
  onOpen: (item: WebArchiveListItem) => void
  onSelectTag?: (tag: string) => void
}) {
  return (
    <div
      data-webarchive-grid
      className="grid grid-cols-1 gap-4 p-4 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4"
    >
      {items.map((item) => {
        const thumb = thumbUrls?.[item.id]
        const isPaywall =
          item.status === 'partial' && (item.why ?? '').toLowerCase().includes('paywall')
        const htmlFailed = item.formats.page_html.status.startsWith('failed:')
        const hasHtml = isFormatUsable(item.formats.page_html)
        const hasReader = isFormatUsable(item.formats.reader_md)
        const hasShot = isFormatUsable(item.formats.shot)
        const hasPdf = isFormatUsable(item.formats.pdf)

        return (
          <article
            key={item.id}
            data-webarchive-grid-card={item.id}
            onClick={() => onOpen(item)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault()
                onOpen(item)
              }
            }}
            role="button"
            tabIndex={0}
            className="group flex cursor-pointer flex-col overflow-hidden rounded-xl border border-border-default bg-layer-1 text-left transition-colors hover:border-border-strong focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:outline-none"
          >
            {/* Thumbnail / Wireframe preview */}
            <div className="relative h-32 overflow-hidden border-b border-border-subtle bg-page">
              {thumb ? (
                <img
                  src={thumb}
                  alt={item.title}
                  className="h-full w-full object-cover object-top"
                />
              ) : (
                <>
                  <div className="h-3.5 border-b border-border-subtle bg-layer-2/70" />
                  <div className="absolute top-6.5 left-3.5 h-2.5 w-3/5 rounded-xs bg-foreground/70" />
                  <div className="absolute top-10.5 left-3.5 h-1.5 w-2/5 rounded-xs bg-fg-secondary/45" />
                  <div
                    className={cn(
                      'absolute top-6 right-3 h-15 w-1/3 rounded-md opacity-85',
                      siteBadgeColor(item.site),
                    )}
                  />
                  {[64, 73, 82, 91, 100, 109].map((top, idx) => (
                    <div
                      key={top}
                      className="absolute left-3.5 h-1 rounded-xs bg-fg-tertiary/25"
                      style={{ top, right: 14 + ((idx * 17) % 52) }}
                    />
                  ))}
                </>
              )}
              <div className="absolute right-2 bottom-2">
                <CardStatusBadge item={item} />
              </div>
              {item.credentialed && (
                <span className="absolute bottom-2 left-2 inline-flex h-4.5 items-center gap-1 rounded bg-layer-1/90 px-1.5 text-[10px] font-semibold tracking-wider text-fg-secondary uppercase backdrop-blur-xs">
                  <Lock className="size-2.5" aria-hidden /> signed-in
                </span>
              )}
              {!item.credentialed && isPaywall && (
                <span className="absolute bottom-2 left-2 inline-flex h-4.5 items-center rounded bg-layer-1/90 px-1.5 text-[10px] font-semibold tracking-wider text-fg-secondary uppercase backdrop-blur-xs">
                  paywall
                </span>
              )}
            </div>

            {/* Card body */}
            <div className="flex flex-1 flex-col gap-1.5 px-3 pt-2.5 pb-3">
              <div className="flex items-center gap-1.5 text-[11.5px] text-fg-secondary">
                <span
                  className={cn(
                    'flex size-4 shrink-0 items-center justify-center rounded text-[9px] font-bold text-white',
                    siteBadgeColor(item.site),
                  )}
                  aria-hidden
                >
                  {siteInitial(item.site)}
                </span>
                <span className="min-w-0 flex-1 truncate">{item.site}</span>
                <span className="shrink-0 text-[11px] text-fg-tertiary">
                  {formatArchiveDate(item.captured_at)}
                </span>
              </div>

              <h4 className="line-clamp-2 text-[13px] leading-snug font-semibold text-foreground group-hover:text-[var(--fg-accent)]">
                {item.title}
              </h4>

              <div className="flex min-h-4.5 items-center gap-1.5">
                <div className="flex min-w-0 flex-1 flex-wrap gap-1">
                  {item.tags.slice(0, 3).map((tag) => (
                    <span
                      key={tag}
                      onClick={(e) => {
                        if (!onSelectTag) return
                        e.stopPropagation()
                        onSelectTag(tag)
                      }}
                      className="text-[11px] font-medium text-[var(--fg-accent)] hover:underline"
                    >
                      #{tag}
                    </span>
                  ))}
                </div>
                {item.later && (
                  <span className="inline-flex h-4.5 shrink-0 items-center rounded-full bg-layer-2 px-2 text-[10.5px] font-medium text-fg-secondary">
                    Later
                  </span>
                )}
              </div>

              {/* Format chips + offline dot */}
              <div className="mt-auto flex flex-wrap items-center gap-1 pt-1">
                {hasHtml && (
                  <span className="rounded border border-border-default px-1 font-mono text-[10px] text-fg-secondary">
                    HTML
                  </span>
                )}
                {htmlFailed && (
                  <span className="rounded border border-border-default px-1 font-mono text-[10px] text-fg-secondary line-through opacity-60">
                    HTML
                  </span>
                )}
                {hasReader && (
                  <span className="rounded border border-border-default px-1 font-mono text-[10px] text-fg-secondary">
                    Reader
                  </span>
                )}
                {hasShot && (
                  <span className="rounded border border-border-default px-1 font-mono text-[10px] text-fg-secondary">
                    PNG
                  </span>
                )}
                {hasPdf && (
                  <span className="rounded border border-border-default px-1 font-mono text-[10px] text-fg-secondary">
                    PDF
                  </span>
                )}
                <span className="flex-1" />
                <span
                  title={item.offline_here ? 'Available offline on this device' : `On ${item.engine}`}
                  className={cn(
                    'font-mono text-[10.5px]',
                    item.offline_here ? 'text-[var(--status-success-fg)]' : 'text-fg-tertiary',
                  )}
                >
                  {item.offline_here ? '● offline' : `◌ on ${item.engine}`}
                </span>
              </div>
            </div>
          </article>
        )
      })}
    </div>
  )
}
