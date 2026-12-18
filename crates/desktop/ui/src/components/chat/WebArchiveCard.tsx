import { memo, useMemo, useState } from 'react'
import { Bookmark, ExternalLink, MoreHorizontal, PanelRight, Copy, Trash2, Check, ChevronDown, ChevronRight, Lock } from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { notify as toast } from '@/lib/notify'
import { openLink } from '@/lib/open-link'
import { fmtBytes } from '@/lib/files'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import type { Entry } from '@/store/sessions'
import { openArchiveTile } from '@/components/tiles/open'
import { useTileHost } from '@/components/tiles/host'
import {
  formatArchiveDate,
  siteBadgeColor,
  siteInitial,
  webArchiveRpc,
  type WebArchiveCaptureSummary,
} from '@/components/webarchive/types'
import { ToolSpinner } from './Indicators'
import { useScopedDisclosure } from './disclosure'

type Tool = Extract<Entry, { kind: 'tool' }>

export interface WebArchiveCardData {
  status: string
  archive?: string
  snapshot?: string
  callId: string
  url: string
  title: string
  site: string
  capturedAt?: string
  formats: Record<string, string>
  words: number
  bytes: number
  credentialed: boolean
  later: boolean
  excerpt?: string | null
  why?: string | null
  thumbDataUrl?: string | null
  engine?: string
  offlineHere?: boolean
  source?: string
  durationLabel?: string
}

function parseSummaryFromTool(tool: Tool): {
  single?: WebArchiveCardData
  batch?: { job?: string; items: WebArchiveCardData[] }
} {
  const args = (tool.args ?? {}) as Record<string, unknown>
  const out = tool.result?.output ?? ''
  let parsed: Record<string, unknown> | null = null
  if (tool.result && !tool.result.isError) {
    // Structured payload may arrive via tool.result.structured or JSON text.
    const maybeStructured = (tool.result as unknown as { structured?: unknown }).structured
    if (maybeStructured && typeof maybeStructured === 'object') {
      parsed = maybeStructured as Record<string, unknown>
    } else if (out.trim().startsWith('{')) {
      try {
        parsed = JSON.parse(out) as Record<string, unknown>
      } catch {
        parsed = null
      }
    }
  }

  if (parsed && Array.isArray(parsed.items)) {
    const items = (parsed.items as Array<Record<string, unknown>>).map((item, idx) =>
      summaryObjectToCard(item, `${tool.callId}-${idx}`),
    )
    return {
      batch: {
        job: typeof parsed.job === 'string' ? parsed.job : undefined,
        items,
      },
    }
  }

  if (parsed && typeof parsed.archive === 'string') {
    return { single: summaryObjectToCard(parsed, tool.callId) }
  }

  // Fallback while capturing or if result was text-only.
  const rawUrl =
    typeof args.url === 'string'
      ? args.url
      : Array.isArray(args.urls) && typeof args.urls[0] === 'string'
        ? args.urls[0]
        : typeof args.view === 'string'
          ? args.view
          : ''
  let site = ''
  try {
    if (rawUrl.startsWith('http')) site = new URL(rawUrl).hostname.replace(/^www\./, '')
  } catch {
    site = rawUrl
  }
  const isBatchArgs = Array.isArray(args.urls) && args.urls.length > 1
  if (isBatchArgs && !tool.result) {
    const urls = (args.urls as unknown[]).filter((u): u is string => typeof u === 'string')
    return {
      batch: {
        items: urls.map((u, idx) => {
          let host = u
          try {
            host = new URL(u).hostname.replace(/^www\./, '')
          } catch {
            // keep raw
          }
          return {
            status: 'pending',
            callId: `${tool.callId}-${idx}`,
            url: u,
            title: host || u,
            site: host,
            formats: { reader: 'pending', page: 'pending', shot: 'pending' },
            words: 0,
            bytes: 0,
            credentialed: false,
            later: Boolean(args.later),
            offlineHere: false,
          }
        }),
      },
    }
  }

  const isError = Boolean(tool.result?.isError)
  const pending = Boolean(tool.pending || !tool.result)
  const archiveMatch = /archive\s+(arc_[0-9A-Za-z_-]+)/.exec(out)
  return {
    single: {
      status: isError ? 'failed' : pending ? 'pending' : 'ok',
      archive: archiveMatch?.[1],
      callId: tool.callId,
      url: rawUrl,
      title: site || (typeof args.view === 'string' ? 'Current web view tile' : 'Web page'),
      site: site || 'web',
      formats: pending
        ? { reader: 'pending', page: 'pending', shot: 'pending' }
        : { reader: 'ok', page: 'ok' },
      words: 0,
      bytes: 0,
      credentialed: typeof args.view === 'string',
      later: Boolean(args.later),
      why: isError ? out : undefined,
      offlineHere: !pending && !isError,
      source: typeof args.view === 'string' ? 'tile' : 'url',
    },
  }
}

function summaryObjectToCard(obj: Record<string, unknown>, fallbackCallId: string): WebArchiveCardData {
  const s = obj as unknown as Partial<WebArchiveCaptureSummary>
  const url = typeof s.url === 'string' ? s.url : ''
  let site = typeof s.site === 'string' ? s.site : ''
  if (!site && url.startsWith('http')) {
    try {
      site = new URL(url).hostname.replace(/^www\./, '')
    } catch {
      site = ''
    }
  }
  return {
    status: typeof s.status === 'string' ? s.status : 'ok',
    archive: typeof s.archive === 'string' ? s.archive : undefined,
    snapshot: typeof s.snapshot === 'string' ? s.snapshot : undefined,
    callId: typeof s.call_id === 'string' ? s.call_id : fallbackCallId,
    url,
    title: typeof s.title === 'string' && s.title.trim() ? s.title : site || url || 'Web archive',
    site: site || 'web',
    capturedAt: typeof s.captured_at === 'string' ? s.captured_at : undefined,
    formats: (s.formats && typeof s.formats === 'object' ? s.formats : {}) as Record<string, string>,
    words: typeof s.words === 'number' ? s.words : 0,
    bytes: typeof s.bytes === 'number' ? s.bytes : 0,
    credentialed: Boolean(s.credentialed),
    later: Boolean(s.later),
    excerpt: typeof s.excerpt === 'string' ? s.excerpt : null,
    why: typeof s.why === 'string' ? s.why : null,
    offlineHere: s.status === 'ok' || s.status === 'unchanged' || s.status === 'partial',
  }
}

/** Status pill matching design doc 252 §8.1. */
function StatusPill({ data }: { data: WebArchiveCardData }) {
  if (data.status === 'pending' || data.status === 'capturing') {
    return (
      <span
        data-archive-status="capturing"
        className="inline-flex h-5.5 shrink-0 items-center gap-1 rounded-full bg-[var(--status-info-bg)] px-2 text-[11px] font-semibold text-[var(--status-info-fg)]"
      >
        <ToolSpinner /> Capturing
      </span>
    )
  }
  if (data.status === 'failed') {
    const needsSignIn = (data.why ?? '').toLowerCase().includes('login')
    return (
      <span
        data-archive-status="failed"
        title={data.why ?? undefined}
        className="inline-flex h-5.5 shrink-0 items-center gap-1 rounded-full bg-[var(--status-danger-bg)] px-2 text-[11px] font-semibold text-[var(--status-danger-fg)]"
      >
        {needsSignIn ? 'Needs sign-in' : 'Failed'}
      </span>
    )
  }
  if (data.status === 'partial') {
    return (
      <span
        data-archive-status="partial"
        title={data.why ?? undefined}
        className="inline-flex h-5.5 shrink-0 items-center gap-1 rounded-full bg-[var(--status-warning-bg)] px-2 text-[11px] font-semibold text-[var(--status-warning-fg)]"
      >
        Partial
      </span>
    )
  }
  if (data.offlineHere === false && data.engine) {
    return (
      <span
        data-archive-status="remote"
        className="inline-flex h-5.5 shrink-0 items-center gap-1 rounded-full bg-layer-2 px-2 text-[11px] font-medium text-fg-secondary"
      >
        ◌ On {data.engine}
      </span>
    )
  }
  return (
    <span
      data-archive-status="offline"
      className="inline-flex h-5.5 shrink-0 items-center gap-1 rounded-full bg-[var(--status-success-bg)] px-2 text-[11px] font-semibold text-[var(--status-success-fg)]"
    >
      <span className="size-1.5 rounded-full bg-current" aria-hidden /> Offline
    </span>
  )
}

/** Presentational chat card — used directly by both chat messages and dev fixtures (252 §8.1). */
export function WebArchiveCardView({
  data,
  onOpenPane,
  onOpenLive,
  onToggleLater,
  onDelete,
  readOnly,
}: {
  data: WebArchiveCardData
  onOpenPane?: () => void
  onOpenLive?: () => void
  onToggleLater?: (next: boolean) => void
  onDelete?: () => void
  readOnly?: boolean
}) {
  const [previewTab, setPreviewTab] = useState<'reader' | 'page' | 'shot'>('reader')
  const [later, setLater] = useState(data.later)
  const [copied, setCopied] = useState(false)

  const usableFormatsCount = useMemo(() => {
    const vals = Object.values(data.formats)
    const n = vals.filter((v) => v === 'ok' || v === 'partial').length
    return n > 0 ? n : data.status === 'ok' ? 3 : 0
  }, [data.formats, data.status])

  const isCapturing = data.status === 'pending' || data.status === 'capturing'
  const isFailed = data.status === 'failed'
  const readingMin = data.words > 0 ? Math.max(1, Math.ceil(data.words / 230)) : null

  const formattedCapturedAt = useMemo(() => {
    if (!data.capturedAt) return null
    const parsedMs = Date.parse(data.capturedAt)
    if (!Number.isNaN(parsedMs)) {
      return formatArchiveDate(Math.floor(parsedMs / 1000))
    }
    return data.capturedAt
  }, [data.capturedAt])

  const subtitle = isCapturing
    ? `${data.site} · capturing… reader ${data.formats.reader === 'ok' ? '✓' : '…'} · page ${data.formats.page === 'ok' ? '✓' : '…'} · screenshot ${data.formats.shot === 'ok' ? '✓' : 'queued'}`
    : [
        data.site,
        formattedCapturedAt ? `captured ${formattedCapturedAt}` : null,
        usableFormatsCount > 0 ? `${usableFormatsCount} formats` : null,
        data.bytes > 0 ? fmtBytes(data.bytes) : null,
      ]
        .filter(Boolean)
        .join(' · ')

  const copyLink = () => {
    const link = data.archive ? `theuth://archives/${data.archive}` : data.url
    void navigator.clipboard?.writeText(link)
    setCopied(true)
    toast.success('Copied archive link')
    setTimeout(() => setCopied(false), 1500)
  }

  return (
    <div
      data-webarchive-card={data.archive ?? data.callId}
      className="my-2 min-w-0 overflow-hidden rounded-xl border border-border-default bg-layer-1 text-foreground shadow-xs"
    >
      {/* Header */}
      <div className="flex items-start gap-2.5 px-3 py-2.5">
        <div
          className={cn(
            'mt-0.5 flex size-6 shrink-0 items-center justify-center rounded-md text-[11px] font-bold text-white',
            siteBadgeColor(data.site),
          )}
          aria-hidden
        >
          {siteInitial(data.site)}
        </div>
        <div className="min-w-0 flex-1">
          <h4 className="truncate text-[13.5px] leading-snug font-semibold text-foreground">
            {data.title}
          </h4>
          <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[11.5px] text-fg-secondary">
            <span className="truncate">{subtitle}</span>
            {data.credentialed && (
              <span className="inline-flex items-center gap-0.5 rounded bg-layer-2 px-1.5 py-0.5 text-[10px] font-medium text-fg-secondary">
                <Lock className="size-2.5" aria-hidden /> signed-in
              </span>
            )}
            {later && (
              <span className="inline-flex items-center gap-0.5 rounded-full bg-layer-2 px-1.5 py-0.5 text-[10px] font-medium text-fg-secondary">
                Later
              </span>
            )}
          </div>
        </div>
        <StatusPill data={data} />
      </div>

      {/* Inline preview (NEVER renders page.html iframe in chat — 252 §8.1) */}
      {!isCapturing && !isFailed && (
        <div className="relative mx-3 max-h-[144px] min-h-[112px] overflow-hidden rounded-lg border border-border-subtle bg-page">
          {previewTab === 'reader' ? (
            <div className="px-3.5 py-2.5 font-serif text-[12.5px] leading-relaxed text-foreground">
              <h5 className="mb-0.5 font-serif text-[14px] leading-snug font-bold">
                {data.title}
              </h5>
              <div className="mb-1.5 font-sans text-[11px] text-fg-secondary">
                {[data.site, readingMin ? `${readingMin} min read` : null]
                  .filter(Boolean)
                  .join(' · ')}
              </div>
              <p className="m-0 text-foreground/90">
                {data.excerpt ||
                  'Saved offline. Open in pane to read the full article, inspect the archived page, or browse snapshots.'}
              </p>
            </div>
          ) : (
            <div className="flex h-full flex-col items-center justify-center gap-2 p-3 text-center">
              {data.thumbDataUrl ? (
                <img
                  src={data.thumbDataUrl}
                  alt={data.title}
                  className="max-h-[104px] rounded border border-border-subtle object-cover"
                />
              ) : (
                <div className="w-full max-w-[260px] rounded-md border border-border-subtle bg-layer-1 p-2.5 text-left">
                  <div className="mb-2 h-2 w-3/5 rounded bg-foreground/60" />
                  <div className="mb-1.5 h-1.5 w-2/5 rounded bg-fg-tertiary/60" />
                  <div className="space-y-1">
                    <div className="h-1 w-full rounded bg-fg-tertiary/30" />
                    <div className="h-1 w-4/5 rounded bg-fg-tertiary/30" />
                    <div className="h-1 w-5/6 rounded bg-fg-tertiary/30" />
                  </div>
                </div>
              )}
              <span className="font-mono text-[11px] text-fg-secondary">
                {previewTab === 'page'
                  ? `Single-file page${data.bytes > 0 ? `, ${fmtBytes(data.bytes)}` : ''} · scripts removed`
                  : data.formats.shot === 'ok'
                    ? 'Full-page screenshot captured'
                    : 'Screenshot pending desktop/tile render'}
              </span>
            </div>
          )}
          {previewTab === 'reader' && (
            <div
              className="pointer-events-none absolute inset-x-0 bottom-0 h-10 bg-gradient-to-t from-page to-transparent"
              aria-hidden
            />
          )}
        </div>
      )}

      {/* Failure / Needs sign-in notice */}
      {isFailed && (
        <div className="mx-3 mb-2 rounded-lg border border-[var(--status-danger-border)]/30 bg-[var(--status-danger-bg)] px-3 py-2 text-xs text-[var(--status-danger-fg)]">
          {data.why || 'Could not capture this page. Open it in a tile and try again.'}
        </div>
      )}

      {/* Footer controls */}
      {!isCapturing && (
        <div className="flex flex-wrap items-center gap-1.5 px-3 py-2">
          {!isFailed && (
            <div
              role="group"
              aria-label="Preview format"
              className="inline-flex h-6.5 overflow-hidden rounded-md border border-border-default bg-page text-[11.5px]"
            >
              {(['reader', 'page', 'shot'] as const).map((tab) => (
                <button
                  key={tab}
                  type="button"
                  aria-pressed={previewTab === tab}
                  onClick={() => setPreviewTab(tab)}
                  className={cn(
                    'border-r border-border-default px-2 last:border-r-0 transition-colors',
                    previewTab === tab
                      ? 'bg-layer-2 font-semibold text-foreground'
                      : 'text-fg-secondary hover:text-foreground',
                  )}
                >
                  {tab === 'reader' ? 'Reader' : tab === 'page' ? 'Page' : 'Shot'}
                </button>
              ))}
            </div>
          )}
          <div className="flex-1" />
          {data.url && onOpenLive && (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-7 gap-1 px-2 text-xs text-fg-secondary"
              onClick={onOpenLive}
            >
              Open live <ExternalLink className="size-3" aria-hidden />
            </Button>
          )}
          {!isFailed && onOpenPane && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              className="h-7 gap-1 px-2.5 text-xs"
              onClick={onOpenPane}
            >
              <PanelRight className="size-3" aria-hidden />
              Open in pane
            </Button>
          )}
          {!readOnly && (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label="More archive actions"
                  className="h-7 w-7 p-0 text-fg-secondary"
                >
                  <MoreHorizontal className="size-3.5" />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem
                  onSelect={() => {
                    const next = !later
                    setLater(next)
                    onToggleLater?.(next)
                  }}
                >
                  <Bookmark className="size-3.5" />
                  {later ? 'Remove from Later' : 'Save for later'}
                </DropdownMenuItem>
                <DropdownMenuItem onSelect={copyLink}>
                  {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
                  Copy link
                </DropdownMenuItem>
                {onDelete && (
                  <>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem variant="destructive" onSelect={onDelete}>
                      <Trash2 className="size-3.5" /> Delete archive
                    </DropdownMenuItem>
                  </>
                )}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
      )}
    </div>
  )
}

/** Stacked batch card for `archive_page(urls=[...])` (252 §8.1). */
export function WebArchiveBatchCard({
  items,
  onOpenItem,
}: {
  items: WebArchiveCardData[]
  onOpenItem?: (item: WebArchiveCardData) => void
}) {
  const [expanded, setExpanded] = useScopedDisclosure('webarchive-batch', true)
  const okCount = items.filter(
    (i) =>
      i.status === 'ok' ||
      i.status === 'complete' ||
      i.status === 'unchanged' ||
      i.status === 'partial',
  ).length
  const failedCount = items.filter((i) => i.status === 'failed').length
  const pendingCount = items.filter((i) => i.status === 'pending').length

  return (
    <div
      data-webarchive-batch
      className="my-2 overflow-hidden rounded-xl border border-border-default bg-layer-1 text-foreground"
    >
      <button
        type="button"
        onClick={() => setExpanded(!expanded)}
        className="flex w-full items-center gap-2 px-3 py-2.5 text-left hover:bg-layer-2/40"
      >
        {expanded ? (
          <ChevronDown className="size-3.5 shrink-0 text-fg-secondary" />
        ) : (
          <ChevronRight className="size-3.5 shrink-0 text-fg-secondary" />
        )}
        <span className="text-[13px] font-semibold">
          Archived {okCount} of {items.length}
        </span>
        {pendingCount > 0 && (
          <span className="text-xs text-[var(--status-info-fg)]">· {pendingCount} capturing</span>
        )}
        {failedCount > 0 && (
          <span className="text-xs text-[var(--status-danger-fg)]">
            · {failedCount} need attention
          </span>
        )}
      </button>
      {expanded && (
        <div className="divide-y divide-border-subtle border-t border-border-subtle">
          {items.map((item) => (
            <div
              key={item.callId}
              className="flex items-center gap-2.5 px-3 py-2 text-xs hover:bg-layer-2/30"
            >
              <span
                className={cn(
                  'flex size-5 shrink-0 items-center justify-center rounded text-[10px] font-bold text-white',
                  siteBadgeColor(item.site),
                )}
              >
                {siteInitial(item.site)}
              </span>
              <div className="min-w-0 flex-1">
                <div className="truncate font-medium">{item.title}</div>
                <div className="truncate text-[11px] text-fg-secondary">{item.site}</div>
              </div>
              <StatusPill data={item} />
              {item.archive && onOpenItem && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="h-6 px-2 text-[11px]"
                  onClick={() => onOpenItem(item)}
                >
                  Open
                </Button>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

/** Chat message card for `archive_page` tool calls (252 §8.1). */
export const WebArchiveCard = memo(function WebArchiveCard({
  tool,
  session,
  readOnly,
}: {
  tool: Tool
  session: string
  readOnly?: boolean
}) {
  const api = useApi()
  const host = useTileHost()
  const rpc = useMemo(() => webArchiveRpc(api), [api])
  const parsed = useMemo(() => parseSummaryFromTool(tool), [tool])

  const openItem = (item: WebArchiveCardData) => {
    const ref = item.archive ?? item.callId
    if (!ref) return
    openArchiveTile(host ?? session, { archiveId: ref, title: item.title })
  }

  if (parsed.batch) {
    return (
      <div className="my-2 min-w-0 text-sm">
        <div className="mb-1 flex items-center gap-1.5 text-[11.5px] text-fg-secondary">
          <span
            className={cn(
              'size-1.5 rounded-full',
              tool.pending || !tool.result
                ? 'bg-[var(--status-info-fg)]'
                : 'bg-[var(--status-success-fg)]',
            )}
          />
          <span className="font-mono">archive_page</span>
          <span>× {parsed.batch.items.length}</span>
        </div>
        <WebArchiveBatchCard items={parsed.batch.items} onOpenItem={openItem} />
      </div>
    )
  }

  const data = parsed.single
  if (!data) return null

  return (
    <div className="my-2 min-w-0 text-sm">
      <div className="mb-1 flex items-center gap-1.5 text-[11.5px] text-fg-secondary">
        <span
          className={cn(
            'size-1.5 rounded-full',
            data.status === 'failed'
              ? 'bg-[var(--status-danger-fg)]'
              : data.status === 'pending'
                ? 'bg-[var(--status-info-fg)]'
                : 'bg-[var(--status-success-fg)]',
          )}
        />
        <span className="font-mono">archive_page</span>
        {data.source === 'tile' && <span>· from your web view tile</span>}
        {data.credentialed && <span>· signed-in</span>}
      </div>
      <WebArchiveCardView
        data={data}
        readOnly={readOnly}
        onOpenPane={data.archive ? () => openItem(data) : undefined}
        onOpenLive={
          data.url
            ? () => {
                void openLink(data.url, { strict: true }).catch((e) =>
                  toast.error(e instanceof Error ? e.message : String(e)),
                )
              }
            : undefined
        }
        onToggleLater={
          data.archive
            ? (next) => {
                void rpc.update({ archiveId: data.archive!, later: next }).catch((e) =>
                  toast.error(e instanceof Error ? e.message : String(e)),
                )
              }
            : undefined
        }
        onDelete={
          data.archive
            ? () => {
                void rpc
                  .delete(data.archive!)
                  .then(() => toast.success('Archive deleted'))
                  .catch((e) => toast.error(e instanceof Error ? e.message : String(e)))
              }
            : undefined
        }
      />
    </div>
  )
})
