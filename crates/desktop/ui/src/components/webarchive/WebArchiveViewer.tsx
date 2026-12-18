import { useMemo, useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Bookmark,
  Check,
  Copy,
  ExternalLink,
  Info,
  Lock,
  MoreHorizontal,
  PanelRight,
  RefreshCw,
  Trash2,
  X,
  ZoomIn,
  ZoomOut,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Skeleton } from '@/components/ui/skeleton'
import { isMobileLayout, useIsMobile } from '@/hooks/use-mobile'
import { fmtBytes } from '@/lib/files'
import { notify as toast } from '@/lib/notify'
import { openLink } from '@/lib/open-link'
import { useApi } from '@/lib/rpc'
import { cn } from '@/lib/utils'
import {
  MOBILE_LARGE_PAGE_BYTES,
  buildSandboxedSrcDoc,
  formatArchiveDate,
  isFormatUsable,
  sanitizeReaderHtmlClient,
  siteBadgeColor,
  siteInitial,
  webArchiveRpc,
  type WebArchiveDetail,
  type WebArchiveFormatPayload,
} from './types'

export type ArchiveViewerTab = 'reader' | 'page' | 'shot'

export interface WebArchiveViewerProps {
  /** Archive id (`arc_…`), snapshot id, call id, or URL. */
  archiveId: string
  /** Optional initial snapshot id. */
  initialSnapshotId?: string
  /** Optional fixture data override (for unit tests and headless screenshot fixtures). */
  fixture?: {
    detail: WebArchiveDetail
    readerHtml?: string | null
    readerMd?: string | null
    pageHtml?: string | null
    shotDataUrl?: string | null
    shotTruncated?: boolean
    initialTab?: ArchiveViewerTab
    initialRailOpen?: boolean
  }
  /** Optional callback after deletion. */
  onDeleted?: () => void
}

function StatusTag({ status }: { status: string }) {
  if (status === 'ok') {
    return (
      <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-success-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-success-fg)] uppercase">
        ok
      </span>
    )
  }
  if (status === 'partial') {
    return (
      <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-warning-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-warning-fg)] uppercase">
        part
      </span>
    )
  }
  if (status.startsWith('skipped:')) {
    return (
      <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-warning-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-warning-fg)] uppercase">
        skip
      </span>
    )
  }
  if (status.startsWith('failed:')) {
    return (
      <span className="inline-flex h-4.5 items-center rounded bg-[var(--status-danger-bg)] px-1.5 text-[10px] font-semibold tracking-wider text-[var(--status-danger-fg)] uppercase">
        fail
      </span>
    )
  }
  return (
    <span className="inline-flex h-4.5 items-center rounded bg-layer-2 px-1.5 text-[10px] font-semibold tracking-wider text-fg-secondary uppercase">
      {status}
    </span>
  )
}

/**
 * Full pane viewer for a saved web archive (design doc 252 §8.2, §8.4, §10.1).
 *
 * - Reader tab (default): serif 16.5/1.65, 660 px measure, theme tokens, sanitised reader HTML.
 * - Original page tab: `<iframe sandbox="" srcDoc={buildSandboxedSrcDoc(html)} />` with strict CSP,
 *   zero scripts, zero network, zoom controls, and mobile lazy-load + 8 MB large-page guard.
 * - Screenshot tab: scrollable 1× image with 16 384 px truncation notice when applicable.
 * - Collapsible side rail (bottom sheet on iPhone 390 px): metadata, formats, snapshot history,
 *   outbound links, and security footnote.
 */
export function WebArchiveViewer({
  archiveId,
  initialSnapshotId,
  fixture,
  onDeleted,
}: WebArchiveViewerProps) {
  const api = useApi()
  const qc = useQueryClient()
  const rpc = useMemo(() => webArchiveRpc(api), [api])
  const isMobile = useIsMobile()

  const [selectedSnapshotId, setSelectedSnapshotId] = useState<string | null>(
    initialSnapshotId ?? null,
  )
  const [tab, setTab] = useState<ArchiveViewerTab>(fixture?.initialTab ?? 'reader')
  const [railOpen, setRailOpen] = useState<boolean>(
    fixture?.initialRailOpen ?? !isMobileLayout(),
  )
  const [pageZoom, setPageZoom] = useState<number>(100)
  const [allowLargeMobilePage, setAllowLargeMobilePage] = useState<boolean>(false)
  const [rearchiving, setRearchiving] = useState<boolean>(false)
  const [copied, setCopied] = useState<boolean>(false)

  const detailQ = useQuery({
    queryKey: ['web-archive', 'detail', archiveId, selectedSnapshotId],
    enabled: !fixture,
    queryFn: () => rpc.get(archiveId, selectedSnapshotId),
  })

  const detail = fixture?.detail ?? detailQ.data
  const activeSnapshot = useMemo(() => {
    if (!detail) return null
    if (selectedSnapshotId) {
      return detail.snapshots.find((s) => s.id === selectedSnapshotId) ?? detail.snapshots[0] ?? null
    }
    return detail.snapshots[0] ?? null
  }, [detail, selectedSnapshotId])

  const formats = activeSnapshot?.formats ?? detail?.item.formats
  const readerAvailable = isFormatUsable(formats?.reader_html) || isFormatUsable(formats?.reader_md)
  const pageAvailable = isFormatUsable(formats?.page_html)
  const shotAvailable = isFormatUsable(formats?.shot)

  const readerHtmlQ = useQuery<WebArchiveFormatPayload>({
    queryKey: ['web-archive', 'fmt', archiveId, activeSnapshot?.id, 'reader_html'],
    enabled: !fixture && Boolean(detail) && tab === 'reader' && isFormatUsable(formats?.reader_html),
    queryFn: () => rpc.readFormat(archiveId, 'reader_html', activeSnapshot?.id ?? null),
  })

  const readerMdQ = useQuery<WebArchiveFormatPayload>({
    queryKey: ['web-archive', 'fmt', archiveId, activeSnapshot?.id, 'reader_md'],
    enabled:
      !fixture &&
      Boolean(detail) &&
      tab === 'reader' &&
      !isFormatUsable(formats?.reader_html) &&
      isFormatUsable(formats?.reader_md),
    queryFn: () => rpc.readFormat(archiveId, 'reader_md', activeSnapshot?.id ?? null),
  })

  const pageBytes = formats?.page_html.bytes ?? 0
  const needsMobileLargeGuard =
    isMobile && pageBytes > MOBILE_LARGE_PAGE_BYTES && !allowLargeMobilePage

  const pageHtmlQ = useQuery<WebArchiveFormatPayload>({
    queryKey: ['web-archive', 'fmt', archiveId, activeSnapshot?.id, 'page_html'],
    enabled:
      !fixture &&
      Boolean(detail) &&
      tab === 'page' &&
      pageAvailable &&
      !needsMobileLargeGuard,
    queryFn: () => rpc.readFormat(archiveId, 'page_html', activeSnapshot?.id ?? null),
  })

  const shotQ = useQuery<WebArchiveFormatPayload>({
    queryKey: ['web-archive', 'fmt', archiveId, activeSnapshot?.id, 'shot'],
    enabled: !fixture && Boolean(detail) && tab === 'shot' && shotAvailable,
    queryFn: () => rpc.readFormat(archiveId, 'shot', activeSnapshot?.id ?? null),
  })

  const readerHtml = fixture ? fixture.readerHtml : readerHtmlQ.data?.data ?? null
  const readerMd = fixture ? fixture.readerMd : readerMdQ.data?.data ?? null
  const pageHtml = fixture ? fixture.pageHtml : pageHtmlQ.data?.data ?? null
  const shotDataUrl = fixture
    ? fixture.shotDataUrl
    : shotQ.data
      ? `data:${shotQ.data.mime};base64,${shotQ.data.data}`
      : null
  const shotTruncated = fixture
    ? Boolean(fixture.shotTruncated)
    : Boolean(shotQ.data?.truncated ?? formats?.shot.truncated)

  if (!detail) {
    if (detailQ.isError) {
      return (
        <div className="flex h-full flex-col items-center justify-center gap-2 p-6 text-center text-sm text-fg-secondary">
          <p>Could not load web archive.</p>
          <p className="font-mono text-xs text-[var(--status-danger-fg)]">
            {detailQ.error instanceof Error ? detailQ.error.message : String(detailQ.error)}
          </p>
        </div>
      )
    }
    return (
      <div className="space-y-4 p-6">
        <Skeleton className="h-8 w-2/3" />
        <Skeleton className="h-4 w-1/3" />
        <Skeleton className="h-64 w-full" />
      </div>
    )
  }

  const { item, manifest, snapshots } = detail
  const displayUrl = manifest?.final_url ?? item.url
  const isHttps = displayUrl.startsWith('https://')
  const urlHostAndPath = (() => {
    try {
      const u = new URL(displayUrl)
      return { proto: `${u.protocol}//`, host: u.host, rest: `${u.pathname}${u.search}` }
    } catch {
      return { proto: '', host: item.site, rest: displayUrl }
    }
  })()

  const handleOpenLive = (url = displayUrl) => {
    void openLink(url, { strict: true }).catch((e) =>
      toast.error(e instanceof Error ? e.message : String(e)),
    )
  }

  const handleRearchive = async () => {
    if (fixture) return
    setRearchiving(true)
    try {
      const res = await rpc.capture({ url: displayUrl, force: false })
      if (res.status === 'unchanged') {
        toast.info(res.why || 'Page unchanged since last capture')
      } else {
        toast.success('Captured fresh snapshot')
        setSelectedSnapshotId(res.snapshot)
      }
      await qc.invalidateQueries({ queryKey: ['web-archive'] })
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    } finally {
      setRearchiving(false)
    }
  }

  const handleCopyLink = () => {
    void navigator.clipboard?.writeText(`theuth://archives/${item.id}`)
    setCopied(true)
    toast.success('Copied archive link')
    setTimeout(() => setCopied(false), 1500)
  }

  const handleToggleLater = async () => {
    if (fixture) return
    try {
      await rpc.update({ archiveId: item.id, later: !item.later })
      await qc.invalidateQueries({ queryKey: ['web-archive'] })
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }

  const handleDelete = async (snapshotId?: string) => {
    if (fixture) return
    try {
      await rpc.delete(item.id, snapshotId ?? null)
      toast.success(snapshotId ? 'Snapshot deleted' : 'Archive deleted')
      await qc.invalidateQueries({ queryKey: ['web-archive'] })
      if (!snapshotId) onDeleted?.()
    } catch (e) {
      toast.error(e instanceof Error ? e.message : String(e))
    }
  }

  const safeReaderHtml = readerHtml ? sanitizeReaderHtmlClient(readerHtml) : null
  const sandboxedPageDoc = pageHtml ? buildSandboxedSrcDoc(pageHtml) : null
  const offlineHere = activeSnapshot?.offline_here ?? item.offline_here

  const railContent = (
    <div className="flex flex-col gap-4 text-xs">
      {/* Snapshot metadata */}
      <div>
        <h6 className="mb-1.5 font-sans text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
          Snapshot
        </h6>
        <dl className="grid grid-cols-[74px_1fr] gap-x-2 gap-y-1">
          <dt className="text-fg-secondary">Captured</dt>
          <dd className="truncate font-medium">
            {formatArchiveDate(activeSnapshot?.captured_at ?? item.captured_at)} ·{' '}
            {activeSnapshot?.engine ?? item.engine}
          </dd>
          <dt className="text-fg-secondary">From</dt>
          <dd className="truncate">
            {activeSnapshot?.source === 'tile' ? 'web view tile' : activeSnapshot?.source ?? 'url'}
            {(activeSnapshot?.credentialed ?? item.credentialed) ? ' (signed in)' : ''}
          </dd>
          {activeSnapshot?.id && (
            <>
              <dt className="text-fg-secondary">Hash</dt>
              <dd className="truncate font-mono text-[11px] text-fg-secondary">
                {activeSnapshot.id.slice(0, 12)}
              </dd>
            </>
          )}
          <dt className="text-fg-secondary">Tags</dt>
          <dd className="truncate text-[var(--fg-accent)]">
            {item.tags.length > 0 ? item.tags.map((t) => `#${t}`).join(' ') : '—'}
          </dd>
          <dt className="text-fg-secondary">Project</dt>
          <dd className="truncate">{item.project || '—'}</dd>
        </dl>
      </div>

      {/* Formats */}
      {formats && (
        <div>
          <h6 className="mb-1.5 font-sans text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
            Formats
          </h6>
          <div className="space-y-1">
            <div className="flex items-center gap-2 py-0.5">
              <StatusTag status={formats.reader_md.status} />
              <span className="flex-1 truncate">Reader (md + html)</span>
              <span className="font-mono text-[11px] text-fg-secondary">
                {formats.reader_html.bytes || formats.reader_md.bytes
                  ? fmtBytes((formats.reader_html.bytes ?? 0) + (formats.reader_md.bytes ?? 0))
                  : '—'}
              </span>
            </div>
            <div className="flex items-center gap-2 py-0.5">
              <StatusTag status={formats.page_html.status} />
              <span className="flex-1 truncate">Single-file page</span>
              <span className="font-mono text-[11px] text-fg-secondary">
                {formats.page_html.bytes ? fmtBytes(formats.page_html.bytes) : '—'}
              </span>
            </div>
            <div className="flex items-center gap-2 py-0.5">
              <StatusTag status={formats.shot.status} />
              <span className="flex-1 truncate">Screenshot</span>
              <span className="font-mono text-[11px] text-fg-secondary">
                {formats.shot.bytes ? fmtBytes(formats.shot.bytes) : formats.shot.status}
              </span>
            </div>
            {manifest?.skipped && manifest.skipped.length > 0 && (
              <div className="flex items-center gap-2 py-0.5">
                <StatusTag status="skipped:size" />
                <span className="flex-1 truncate">
                  {manifest.skipped.length} skipped asset{manifest.skipped.length === 1 ? '' : 's'}
                </span>
                <span className="font-mono text-[11px] text-fg-secondary">
                  {manifest.skipped[0]?.kind}
                </span>
              </div>
            )}
          </div>
        </div>
      )}

      {/* Snapshot history */}
      <div>
        <h6 className="mb-1.5 font-sans text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
          Snapshots · {snapshots.length}
        </h6>
        <div className="space-y-1">
          {snapshots.map((snap, idx) => {
            const selected = snap.id === activeSnapshot?.id
            return (
              <button
                key={snap.id}
                type="button"
                data-snapshot-item={snap.id}
                onClick={() => setSelectedSnapshotId(snap.id)}
                className={cn(
                  'flex w-full items-start gap-2 rounded-lg px-2 py-1.5 text-left transition-colors',
                  selected ? 'bg-layer-2 text-foreground' : 'hover:bg-layer-2/50 text-fg-secondary',
                )}
              >
                <span
                  className={cn(
                    'mt-1.5 size-2 shrink-0 rounded-full',
                    selected ? 'bg-foreground' : 'bg-fg-tertiary',
                  )}
                />
                <div className="min-w-0 flex-1">
                  <div className="truncate font-medium text-foreground">
                    {formatArchiveDate(snap.captured_at)} · {snap.engine}
                  </div>
                  <div className="font-mono text-[11px] text-fg-secondary">
                    {snap.word_delta != null ? (
                      <>
                        <span
                          className={
                            snap.word_delta >= 0
                              ? 'text-[var(--status-success-fg)]'
                              : 'text-[var(--status-danger-fg)]'
                          }
                        >
                          {snap.word_delta >= 0 ? `+${snap.word_delta}` : snap.word_delta}
                        </span>{' '}
                        words
                      </>
                    ) : idx === snapshots.length - 1 ? (
                      'first capture'
                    ) : (
                      `${snap.words ?? 0} words`
                    )}
                  </div>
                </div>
              </button>
            )
          })}
        </div>
      </div>

      {/* Outbound links (for navigating out of the inert Original page sandbox, 252 §10.1) */}
      {manifest?.links && manifest.links.length > 0 && (
        <div>
          <h6 className="mb-1.5 font-sans text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
            Outbound links · {manifest.links.length}
          </h6>
          <div className="max-h-36 space-y-1 overflow-y-auto pr-1">
            {manifest.links.slice(0, 12).map((lnk) => (
              <button
                key={lnk.url}
                type="button"
                onClick={() => handleOpenLive(lnk.url)}
                className="flex w-full items-center gap-1.5 truncate rounded px-1 py-0.5 text-left text-[11.5px] text-[var(--fg-accent)] hover:bg-layer-2"
              >
                <ExternalLink className="size-3 shrink-0" />
                <span className="truncate">{lnk.text}</span>
              </button>
            ))}
          </div>
        </div>
      )}

      {/* Security footnote */}
      <p className="mt-auto text-[11.5px] leading-relaxed text-fg-tertiary">
        Archived pages never run scripts or reach the network. Links open the live site in a new
        tile.
      </p>
    </div>
  )

  return (
    <div
      data-webarchive-viewer={item.id}
      className="flex h-full min-h-0 w-full min-w-0 flex-col overflow-hidden bg-layer-1 text-foreground"
    >
      {/* Top bar */}
      <header className="flex shrink-0 items-center gap-1.5 border-b border-border-default px-2.5 py-2 sm:gap-2 sm:px-4">
        <div
          className={cn(
            'flex size-6 shrink-0 items-center justify-center rounded-md text-[11px] font-bold text-white',
            siteBadgeColor(item.site),
          )}
          aria-hidden
        >
          {siteInitial(item.site)}
        </div>

        {/* Read-only original URL bar */}
        <div
          className="flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-lg border border-border-default bg-page px-2.5 font-mono text-[11.5px] text-fg-secondary"
          title={displayUrl}
        >
          {isHttps && <Lock className="size-3 shrink-0 text-fg-tertiary" aria-hidden />}
          <span className="truncate">
            {urlHostAndPath.proto}
            <strong className="font-medium text-foreground">{urlHostAndPath.host}</strong>
            {urlHostAndPath.rest}
          </span>
        </div>

        {/* Offline badge */}
        <span
          data-viewer-offline-badge
          className={cn(
            'inline-flex h-5.5 shrink-0 items-center gap-1.5 rounded-full px-2 text-[11px] font-semibold',
            offlineHere
              ? 'bg-[var(--status-success-bg)] text-[var(--status-success-fg)]'
              : 'bg-layer-2 text-fg-secondary',
          )}
        >
          <span className="size-1.5 rounded-full bg-current" aria-hidden />
          {offlineHere ? (
            <>
              <span className="sm:hidden">Offline</span>
              <span className="hidden sm:inline">Offline copy</span>
            </>
          ) : (
            `On ${activeSnapshot?.engine ?? item.engine}`
          )}
        </span>

        <div className="flex shrink-0 items-center gap-0.5 sm:gap-1">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            aria-label="Open live"
            className="h-7 w-7 gap-1 p-0 text-xs text-fg-secondary sm:w-auto sm:px-2"
            onClick={() => handleOpenLive()}
          >
            <span className="hidden sm:inline">Open live</span>
            <ExternalLink className="size-3.5" aria-hidden />
          </Button>
          <Button
            type="button"
            variant="outline"
            size="sm"
            aria-label="Re-archive"
            disabled={rearchiving}
            className="h-7 w-7 gap-1 p-0 text-xs md:w-auto md:px-2"
            onClick={() => void handleRearchive()}
          >
            <RefreshCw className={cn('size-3', rearchiving && 'animate-spin')} aria-hidden />
            <span className="hidden md:inline">Re-archive</span>
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="sm"
            aria-label={railOpen ? 'Hide details' : 'Show details'}
            aria-pressed={railOpen}
            className="h-7 w-7 p-0 text-fg-secondary"
            onClick={() => setRailOpen((o) => !o)}
          >
            {isMobile ? <Info className="size-4" /> : <PanelRight className="size-4" />}
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                aria-label="More archive actions"
                className="h-7 w-7 p-0 text-fg-secondary"
              >
                <MoreHorizontal className="size-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem onSelect={() => void handleToggleLater()}>
                <Bookmark className="size-3.5" />
                {item.later ? 'Remove from Later' : 'Save for later'}
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={handleCopyLink}>
                {copied ? <Check className="size-3.5" /> : <Copy className="size-3.5" />}
                Copy archive link
              </DropdownMenuItem>
              <DropdownMenuSeparator />
              {activeSnapshot && snapshots.length > 1 && (
                <DropdownMenuItem
                  variant="destructive"
                  onSelect={() => void handleDelete(activeSnapshot.id)}
                >
                  <Trash2 className="size-3.5" /> Delete this snapshot
                </DropdownMenuItem>
              )}
              <DropdownMenuItem variant="destructive" onSelect={() => void handleDelete()}>
                <Trash2 className="size-3.5" /> Delete archive
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </header>

      {/* Format tabs */}
      <nav
        role="tablist"
        aria-label="Archive formats"
        className="flex h-10 shrink-0 items-end gap-1 overflow-x-auto border-b border-border-default px-3 sm:px-4"
      >
        {(
          [
            {
              id: 'reader' as const,
              label: 'Reader',
              available: readerAvailable,
              size: formats
                ? (formats.reader_html.bytes ?? 0) + (formats.reader_md.bytes ?? 0)
                : 0,
              reason: formats?.reader_md.reason ?? formats?.reader_md.status,
            },
            {
              id: 'page' as const,
              label: 'Original page',
              available: pageAvailable,
              size: formats?.page_html.bytes ?? 0,
              reason: formats?.page_html.reason ?? formats?.page_html.status,
            },
            {
              id: 'shot' as const,
              label: 'Screenshot',
              available: shotAvailable,
              size: formats?.shot.bytes ?? 0,
              reason: formats?.shot.reason ?? formats?.shot.status,
            },
          ] as const
        ).map((t) => {
          const active = tab === t.id
          return (
            <button
              key={t.id}
              type="button"
              role="tab"
              aria-selected={active}
              disabled={!t.available}
              title={!t.available ? `Unavailable (${t.reason ?? 'off'})` : undefined}
              onClick={() => {
                setTab(t.id)
                if (t.id !== 'page') setAllowLargeMobilePage(false)
              }}
              className={cn(
                'inline-flex h-8.5 shrink-0 items-center gap-1.5 whitespace-nowrap border-b-2 px-2.5 text-[12.5px] transition-colors',
                active
                  ? 'border-foreground font-semibold text-foreground'
                  : 'border-transparent text-fg-secondary hover:text-foreground',
                !t.available && 'cursor-not-allowed opacity-45 hover:text-fg-secondary',
              )}
            >
              <span>{t.label}</span>
              {t.size > 0 && (
                <span className="hidden font-mono text-[10.5px] opacity-75 sm:inline">{fmtBytes(t.size)}</span>
              )}
            </button>
          )
        })}

        {tab === 'page' && pageAvailable && (
          <div className="ml-auto mb-1.5 hidden items-center gap-1 sm:flex">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-label="Zoom out"
              className="h-6 w-6 p-0"
              onClick={() => setPageZoom((z) => Math.max(50, z - 15))}
            >
              <ZoomOut className="size-3.5" />
            </Button>
            <span className="w-10 text-center font-mono text-[11px] text-fg-secondary">
              {pageZoom}%
            </span>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-label="Zoom in"
              className="h-6 w-6 p-0"
              onClick={() => setPageZoom((z) => Math.min(200, z + 15))}
            >
              <ZoomIn className="size-3.5" />
            </Button>
          </div>
        )}
      </nav>

      {/* Main body + collapsible side rail */}
      <div className="relative flex min-h-0 min-w-0 flex-1 overflow-hidden">
        <div className="min-h-0 min-w-0 flex-1 overflow-x-hidden overflow-y-auto bg-page">
          {tab === 'reader' && (
            <article className="mx-auto w-full min-w-0 max-w-[660px] px-4 py-6 sm:px-7 sm:py-7">
              <div className="font-sans text-[11px] font-semibold tracking-wider text-fg-tertiary uppercase">
                {item.site}
              </div>
              <h1 className="mt-2 mb-2.5 font-serif text-[26px] leading-[1.18] font-bold tracking-tight text-foreground sm:text-[30px]">
                {manifest?.title ?? item.title}
              </h1>
              <div className="mb-5 text-[12.5px] text-fg-secondary">
                {[
                  manifest?.byline ? `By ${manifest.byline}` : null,
                  manifest?.published ? manifest.published.slice(0, 10) : null,
                  manifest?.reading_min ? `${manifest.reading_min} min read` : null,
                  item.credentialed ? 'captured from your signed-in session' : null,
                ]
                  .filter(Boolean)
                  .join(' · ')}
              </div>

              {safeReaderHtml ? (
                <div
                  data-reader-content
                  onClick={(e) => {
                    const anchor = (e.target as Element | null)?.closest('a')
                    const href = anchor?.getAttribute('href')
                    if (href && /^https?:\/\//i.test(href)) {
                      e.preventDefault()
                      handleOpenLive(href)
                    }
                  }}
                  className="min-w-0 break-words font-serif text-[16px] leading-[1.65] text-foreground sm:text-[16.5px] [&_a]:text-[var(--fg-accent)] [&_a]:underline [&_blockquote]:my-4 [&_blockquote]:border-l-2 [&_blockquote]:border-border-strong [&_blockquote]:pl-4 [&_blockquote]:italic [&_code]:rounded [&_code]:bg-layer-2 [&_code]:px-1 [&_code]:font-mono [&_code]:text-[13px] [&_figcaption]:px-2.5 [&_figcaption]:py-1.5 [&_figcaption]:font-sans [&_figcaption]:text-[11.5px] [&_figcaption]:text-fg-secondary [&_figure]:my-4 [&_figure]:max-w-full [&_figure]:overflow-hidden [&_figure]:rounded-lg [&_figure]:border [&_figure]:border-border-default [&_h2]:mt-6 [&_h2]:mb-2 [&_h2]:font-serif [&_h2]:text-xl [&_h2]:font-bold [&_h3]:mt-4 [&_h3]:mb-1.5 [&_h3]:font-serif [&_h3]:text-lg [&_h3]:font-bold [&_img]:block [&_img]:h-auto [&_img]:max-w-full [&_p]:mb-3.5 [&_pre]:my-4 [&_pre]:max-w-full [&_pre]:overflow-x-auto [&_pre]:rounded-lg [&_pre]:bg-layer-2 [&_pre]:p-3 [&_pre]:font-mono [&_pre]:text-xs"
                  dangerouslySetInnerHTML={{ __html: safeReaderHtml }}
                />
              ) : readerMd ? (
                <div className="font-serif text-[16.5px] leading-[1.65] whitespace-pre-wrap text-foreground">
                  {readerMd}
                </div>
              ) : readerHtmlQ.isPending || readerMdQ.isPending ? (
                <div className="space-y-3">
                  <Skeleton className="h-4 w-full" />
                  <Skeleton className="h-4 w-11/12" />
                  <Skeleton className="h-4 w-4/5" />
                </div>
              ) : (
                <p className="text-sm text-fg-secondary">
                  Reader view is unavailable for this snapshot.
                </p>
              )}
            </article>
          )}

          {tab === 'page' && (
            <div className="flex h-full min-h-[420px] flex-col">
              {needsMobileLargeGuard ? (
                <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
                  <p className="text-sm font-medium">
                    Large archived page · {fmtBytes(pageBytes)}
                  </p>
                  <p className="max-w-xs text-xs text-fg-secondary">
                    Archived HTML loads on demand on phones to keep memory low.
                  </p>
                  <Button
                    type="button"
                    size="sm"
                    onClick={() => setAllowLargeMobilePage(true)}
                  >
                    Load archived page
                  </Button>
                </div>
              ) : sandboxedPageDoc ? (
                <div className="h-full w-full flex-1 overflow-auto bg-white">
                  <iframe
                    data-webarchive-sandbox-iframe
                    title={`Archived page: ${item.title}`}
                    sandbox=""
                    referrerPolicy="no-referrer"
                    srcDoc={sandboxedPageDoc}
                    className="h-full min-h-[600px] w-full border-0"
                    style={
                      pageZoom !== 100
                        ? {
                            width: `${(100 * 100) / pageZoom}%`,
                            height: `${(100 * 100) / pageZoom}%`,
                            transform: `scale(${pageZoom / 100})`,
                            transformOrigin: '0 0',
                          }
                        : undefined
                    }
                  />
                </div>
              ) : pageHtmlQ.isPending ? (
                <div className="p-6">
                  <Skeleton className="h-96 w-full" />
                </div>
              ) : (
                <div className="flex flex-1 items-center justify-center p-6 text-sm text-fg-secondary">
                  Single-file page is unavailable for this snapshot.
                </div>
              )}
            </div>
          )}

          {tab === 'shot' && (
            <div className="flex flex-col items-center p-4">
              {shotTruncated && (
                <div
                  data-shot-truncated
                  className="mb-3 rounded-lg border border-[var(--status-warning-border)]/40 bg-[var(--status-warning-bg)] px-3 py-1.5 text-xs text-[var(--status-warning-fg)]"
                >
                  Screenshot truncated at 16 384 px height cap.
                </div>
              )}
              {shotDataUrl ? (
                <img
                  src={shotDataUrl}
                  alt={`Screenshot of ${item.title}`}
                  className="max-w-full rounded-lg border border-border-default shadow-sm"
                />
              ) : shotQ.isPending ? (
                <Skeleton className="h-96 w-full max-w-3xl" />
              ) : (
                <p className="py-12 text-sm text-fg-secondary">
                  No screenshot captured for this snapshot yet.
                </p>
              )}
            </div>
          )}
        </div>

        {/* Desktop / iPad collapsible right side rail */}
        {railOpen && !isMobile && (
          <aside
            data-webarchive-rail
            className="flex w-[268px] shrink-0 flex-col overflow-y-auto border-l border-border-default bg-layer-1 p-3.5"
          >
            {railContent}
          </aside>
        )}

        {/* iPhone / compact mobile bottom sheet for side rail (252 §8.4) */}
        {railOpen && isMobile && (
          <div
            data-webarchive-rail-sheet
            className="absolute inset-x-0 bottom-0 z-40 max-h-[70%] overflow-y-auto rounded-t-2xl border-t border-border-strong bg-layer-1 p-4 shadow-xl"
          >
            <div className="mb-3 flex items-center justify-between">
              <span className="text-xs font-semibold tracking-wider text-fg-tertiary uppercase">
                Archive details
              </span>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 w-6 p-0"
                onClick={() => setRailOpen(false)}
              >
                <X className="size-4" />
              </Button>
            </div>
            {railContent}
          </div>
        )}
      </div>
    </div>
  )
}
