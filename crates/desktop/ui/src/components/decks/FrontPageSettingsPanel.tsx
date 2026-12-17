// 249 §3.2, D8, P4: Front page settings panel (feeds, OPML import/export, weight/mute, editorial brief,
// model picker with estimated cost per edition, cadence, and budget). Every change goes through the deck's
// declared actions (`add_feed`, `set_feed`, `remove_feed`, `import_opml`, `set_model`, `set_brief`,
// `set_limits`, `write_now`, `retry_feed`) — never creating a new script revision.

import { Lock, MoreHorizontal, RefreshCw, Trash2 } from 'lucide-react'
import { type ChangeEvent, useEffect, useMemo, useRef, useState } from 'react'
import type { InvokeActionOptions } from '@/components/chat/surface/deck-context'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { notify } from '@/lib/notify'
import { cn } from '@/lib/utils'
import { formatInterval } from './deck-format'
import { DeckIntervalPicker } from './DeckIntervalPicker'
import { sourceGlyphStyle } from './deck-markdown'
import { buildOpml, planOpmlImport } from './frontpage-opml'
import type {
  FrontPageConfigData,
  FrontPageFeedRow,
  FrontPageLastImport,
  FrontPageModelPricing,
  FrontPageWeight,
} from './frontpage-rpc'
import type { DeckRuntimeSummary, InteractResponse, ScriptRevision } from './types'

const BRIEF_MAX_CHARS = 1000
const DEFAULT_VISIBLE_FEEDS = 9

export type FrontPageSettingsActionInvoker = (
  action: string,
  args: Record<string, unknown>,
  opts?: InvokeActionOptions,
) => Promise<InteractResponse | null>

export type FrontPageSettingsPanelProps = {
  deckId: string
  deckTitle?: string
  sectionId?: string
  config: FrontPageConfigData
  models: readonly FrontPageModelPricing[]
  runtimeSummary?: DeckRuntimeSummary | null
  activeScript?: ScriptRevision | null
  /** Read-only viewer mode (P4-3): all mutating controls disabled, Export OPML stays available. */
  readOnly?: boolean
  /** Calls the deck's declared action (`deck_interact` with `human_press: true`). */
  invokeAction: FrontPageSettingsActionInvoker
  /** Optional owner-only schedule updater (`deck_schedule_set`). */
  onChangeSchedule?: (intervalSecs: number | null, cron: string | null) => Promise<void>
  /** Optional owner-only daily cap updater (`deck_limits_set`, 249 §6.2). */
  onChangeDailyLimits?: (usdPerDay: number, callsPerDay?: number) => Promise<void>
  /** Close button callback when shown as an expandable settings panel. */
  onClose?: () => void
  /** Initial feed expansion state (false = show first 9 feeds with "+ N more feeds · show all"). */
  defaultShowAllFeeds?: boolean
  className?: string
}

/** Estimate per-edition USD cost for `model` given current window item count and token caps (249 §3.2, §6.1). */
export function estimateEditionCostUsd(
  model: FrontPageModelPricing,
  windowItemCount: number,
  inputTokenCap: number,
  outputTokenCap: number,
): number {
  if (model.local || (model.inputPerMillionUsd === 0 && model.outputPerMillionUsd === 0)) return 0
  // ~140 input tokens per item (title + summary + metadata + 10% margin), clamped to per-edition input cap.
  const estInput = Math.min(Math.max(inputTokenCap, 1000), Math.max(windowItemCount, 1) * 140 + 1200)
  // Typical edition output is ~1.8k tokens, bounded by output cap.
  const estOutput = Math.min(Math.max(outputTokenCap, 500), 1800)
  return (estInput / 1_000_000) * model.inputPerMillionUsd + (estOutput / 1_000_000) * model.outputPerMillionUsd
}

export function formatEstCost(usd: number, local?: boolean): string {
  if (local || usd === 0) return '$0.00'
  return `≈ $${usd.toFixed(2)}`
}

function formatSpacedInt(n: number): string {
  return String(Math.round(n)).replace(/\B(?=(\d{3})+(?!\d))/g, ' ')
}

function feedHostPath(url: string): string {
  try {
    const u = new URL(url)
    const host = u.hostname.replace(/^www\./, '')
    const path = u.pathname === '/' ? '' : u.pathname.replace(/\/$/, '')
    return `${host}${path}`
  } catch {
    return url
  }
}

function formatShortTime(iso?: string | null): string {
  if (!iso) return ''
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return iso
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`
}

function formatShortDate(iso?: string | null): string {
  if (!iso) return ''
  const d = new Date(iso)
  if (Number.isNaN(d.getTime())) return iso
  const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec']
  return `${months[d.getMonth()]} ${d.getDate()}`
}

function feedStatusBadge(feed: FrontPageFeedRow): { label: string; tone: 'ok' | 'soft' | 'warn' | 'danger'; locked?: boolean } {
  const outcome = (feed.outcome ?? 'ok').toLowerCase()
  if (feed.dead_since || outcome === 'gone') {
    const since = feed.dead_since ? ` since ${formatShortDate(feed.dead_since)}` : ''
    return { label: `dead${since}`, tone: 'danger' }
  }
  if (outcome === 'rate_limited') {
    const retry = feed.next_try_at ? ` · ${formatShortTime(feed.next_try_at)}` : ''
    return { label: `rate limited${retry}`, tone: 'warn' }
  }
  if (outcome === 'not_modified') {
    return { label: 'not modified', tone: 'soft' }
  }
  if (outcome === 'timeout' || outcome === 'server_error') {
    const retry = feed.next_try_at ? ` ${formatShortTime(feed.next_try_at)}` : ''
    const fails = feed.fail_count ? ` (${feed.fail_count})` : ''
    return { label: `retrying${retry}${fails}`, tone: 'warn' }
  }
  if (outcome === 'not_a_feed') {
    return { label: 'not a feed', tone: 'danger' }
  }
  if (outcome === 'parse_error' || outcome === 'too_large' || outcome === 'forbidden' || outcome === 'not_found') {
    return { label: outcome.replaceAll('_', ' '), tone: 'danger' }
  }
  if (feed.summary_only) {
    return { label: 'ok · summary only', tone: 'ok', locked: true }
  }
  return { label: 'ok', tone: 'ok' }
}

const BADGE_TONE_CLASS = {
  ok: 'bg-success-bg text-success',
  soft: 'bg-layer-2 text-fg-secondary',
  warn: 'bg-warning-bg text-warning',
  danger: 'bg-danger-bg text-danger',
} as const

const WEIGHT_OPTIONS: readonly { value: FrontPageWeight; label: string }[] = [
  { value: 'less', label: 'Less' },
  { value: 'normal', label: 'Normal' },
  { value: 'more', label: 'More' },
]

export function FrontPageSettingsPanel({
  deckId,
  deckTitle = 'My front page',
  sectionId = 's5',
  config,
  models,
  runtimeSummary,
  activeScript,
  readOnly = false,
  invokeAction,
  onChangeSchedule,
  onChangeDailyLimits,
  onClose,
  defaultShowAllFeeds = false,
  className,
}: FrontPageSettingsPanelProps) {
  const [feedUrl, setFeedUrl] = useState('')
  const [busyAction, setBusyAction] = useState<string | null>(null)
  const [actionError, setActionError] = useState<string | null>(null)
  const [showAllFeeds, setShowAllFeeds] = useState(defaultShowAllFeeds)
  const [briefDraft, setBriefDraft] = useState(config.brief)
  const [lastImport, setLastImport] = useState<FrontPageLastImport | null>(config.last_import ?? null)
  const [minGapDraft, setMinGapDraft] = useState(String(config.limits.min_gap_min))
  const [usdEditionDraft, setUsdEditionDraft] = useState(config.limits.usd_per_edition.toFixed(2))
  const [usdDayDraft, setUsdDayDraft] = useState(config.limits.usd_per_day.toFixed(2))
  const [editionsDayDraft, setEditionsDayDraft] = useState(String(config.limits.editions_per_day))
  const fileInputRef = useRef<HTMLInputElement>(null)

  useEffect(() => {
    setBriefDraft(config.brief)
  }, [config.brief])

  useEffect(() => {
    setMinGapDraft(String(config.limits.min_gap_min))
    setUsdEditionDraft(config.limits.usd_per_edition.toFixed(2))
    setUsdDayDraft(config.limits.usd_per_day.toFixed(2))
    setEditionsDayDraft(String(config.limits.editions_per_day))
  }, [
    config.limits.min_gap_min,
    config.limits.usd_per_edition,
    config.limits.usd_per_day,
    config.limits.editions_per_day,
  ])

  const counts = useMemo(() => {
    let muted = 0
    let dead = 0
    for (const f of config.feeds) {
      if (f.muted) muted += 1
      if (f.dead_since || f.outcome === 'gone') dead += 1
    }
    return { total: config.feeds.length, muted, dead }
  }, [config.feeds])

  const visibleFeeds = showAllFeeds ? config.feeds : config.feeds.slice(0, DEFAULT_VISIBLE_FEEDS)
  const hiddenFeedCount = Math.max(0, config.feeds.length - visibleFeeds.length)
  const windowItems = config.window_item_count ?? Math.min(config.limits.max_items, 142)

  const runDeclaredAction = async (action: string, args: Record<string, unknown>) => {
    if (readOnly) return null
    setBusyAction(action)
    setActionError(null)
    try {
      const res = await invokeAction(action, args, { silent: true })
      if (res && res.ok === false) {
        const msg = res.error || `Action "${action}" failed`
        setActionError(msg)
        notify.error(msg)
      }
      return res
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      setActionError(msg)
      notify.error(msg)
      return null
    } finally {
      setBusyAction(null)
    }
  }

  const handleAddFeed = async () => {
    const trimmed = feedUrl.trim()
    if (!trimmed || readOnly) return
    const res = await runDeclaredAction('add_feed', { url: trimmed })
    if (!res || res.ok !== false) {
      setFeedUrl('')
    }
  }

  const handleWeight = async (feed: FrontPageFeedRow, weight: FrontPageWeight) => {
    if (readOnly || feed.weight === weight) return
    await runDeclaredAction('set_feed', { feed_id: feed.id, weight })
  }

  const handleToggleMute = async (feed: FrontPageFeedRow) => {
    if (readOnly) return
    await runDeclaredAction('set_feed', { feed_id: feed.id, muted: !feed.muted })
  }

  const handleRetryFeed = async (feed: FrontPageFeedRow) => {
    if (readOnly) return
    await runDeclaredAction('retry_feed', { feed_id: feed.id })
  }

  const handleRemoveFeed = async (feed: FrontPageFeedRow) => {
    if (readOnly) return
    await runDeclaredAction('remove_feed', { feed_id: feed.id })
  }

  const handleOpmlFileChange = async (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (!file || readOnly) return
    try {
      const xml = await file.text()
      const plan = planOpmlImport(
        xml,
        config.feeds.map((f) => f.url),
      )
      setLastImport({
        filename: file.name,
        total: plan.totalInFile,
        skipped: plan.skippedDuplicates,
        added: plan.toAdd.length,
      })
      if (plan.toAdd.length === 0) {
        notify(`All ${plan.totalInFile} feeds in ${file.name} are already present`)
        return
      }
      await runDeclaredAction('import_opml', { feeds: plan.toAdd })
      notify(`Imported ${plan.toAdd.length} feeds from ${file.name}`)
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      setActionError(msg)
      notify.error(`OPML import failed: ${msg}`)
    }
  }

  const handleExportOpml = () => {
    const xml = buildOpml(
      config.feeds.map((f) => ({ url: f.url, title: f.title })),
      deckTitle,
    )
    const blob = new Blob([xml], { type: 'text/x-opml+xml;charset=utf-8' })
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    const slug = deckTitle.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'front-page'
    a.download = `${slug}-feeds.opml`
    a.click()
    URL.revokeObjectURL(url)
    notify(`Exported ${config.feeds.length} feeds to OPML`)
  }

  const handleCommitBrief = async () => {
    if (readOnly) return
    const next = briefDraft.slice(0, BRIEF_MAX_CHARS)
    if (next === config.brief) return
    await runDeclaredAction('set_brief', { brief: next })
  }

  const handleSelectModel = async (modelId: string | null) => {
    if (readOnly || modelId === config.model) return
    await runDeclaredAction('set_model', { model: modelId })
  }

  const handleCommitLimits = async (
    patch: Partial<{
      min_gap_min: number
      usd_per_edition: number
      usd_per_day: number
      editions_per_day: number
    }>,
  ) => {
    if (readOnly) return
    const nextLimits = {
      min_gap_min: patch.min_gap_min ?? config.limits.min_gap_min,
      usd_per_edition: patch.usd_per_edition ?? config.limits.usd_per_edition,
      usd_per_day: patch.usd_per_day ?? config.limits.usd_per_day,
      editions_per_day: patch.editions_per_day ?? config.limits.editions_per_day,
      input_tokens: config.limits.input_tokens,
      output_tokens: config.limits.output_tokens,
      window_hours: config.limits.window_hours,
      max_items: config.limits.max_items,
    }
    if (patch.usd_per_day !== undefined && onChangeDailyLimits) {
      await onChangeDailyLimits(patch.usd_per_day)
    }
    await runDeclaredAction('set_limits', nextLimits)
  }

  const handleWriteNow = async () => {
    const res = await runDeclaredAction('write_now', {})
    if (res && res.ok !== false) {
      const payload = res.result as { status?: string; queued?: boolean } | null | undefined
      if (payload?.queued || payload?.status === 'queued') {
        notify('Writing a new edition — streaming onto the page…')
        onClose?.()
      }
    }
  }

  const spendCap = config.spend.cap_usd || config.limits.usd_per_day || 0.5
  const spendPct = Math.max(0, Math.min(100, spendCap > 0 ? (config.spend.usd / spendCap) * 100 : 0))
  const spendMeterClass =
    spendPct >= 100 ? 'bg-danger' : spendPct >= 80 ? 'bg-warning' : 'bg-success'

  const scheduleLabel =
    formatInterval(runtimeSummary?.interval_secs ?? activeScript?.interval_secs ?? 1800, runtimeSummary?.cron ?? activeScript?.schedule_cron) ??
    'every 30 min'

  const scriptStatus = activeScript?.status ?? 'approved'
  const scriptRev = activeScript?.rev ?? 1

  const summaryBits = [
    `${counts.total} ${counts.total === 1 ? 'feed' : 'feeds'}`,
    ...(counts.muted > 0 ? [`${counts.muted} muted`] : []),
    ...(counts.dead > 0 ? [`${counts.dead} dead`] : []),
  ].join(' · ')

  return (
    <section
      data-frontpage-settings={deckId}
      data-frontpage-settings-section={sectionId}
      data-frontpage-readonly={readOnly ? 'true' : undefined}
      aria-label="Front page settings"
      className={cn(
        'overflow-hidden rounded-xl border border-border bg-card text-foreground',
        className,
      )}
    >
      {/* Header */}
      <div className="flex flex-wrap items-center gap-2.5 border-b border-border px-4 py-3 sm:px-5">
        <h2 className="text-base font-semibold tracking-tight text-foreground">Front page settings</h2>
        <span
          data-fp-feeds-summary
          className="inline-flex h-5.5 items-center rounded-full bg-layer-2 px-2.5 text-[11.5px] font-medium text-fg-secondary"
        >
          {summaryBits}
        </span>
        {readOnly && (
          <span
            data-fp-readonly-badge
            className="inline-flex h-5.5 items-center rounded-full bg-info-bg px-2 text-[11px] font-medium text-info"
          >
            Read-only viewer
          </span>
        )}
        <div className="min-w-0 flex-1" />
        {onClose && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            data-fp-settings-close
            onClick={onClose}
            className="h-7 text-fg-secondary hover:text-foreground pointer-coarse:min-h-11 pointer-coarse:px-3"
          >
            Close
          </Button>
        )}
      </div>

      {actionError && (
        <div
          role="alert"
          data-fp-settings-error
          className="border-b border-danger/30 bg-danger-bg px-4 py-2 text-xs text-danger sm:px-5"
        >
          {actionError}
        </div>
      )}

      {/* Two-column body (desktop) / single-column stack (phone) */}
      <div className="grid grid-cols-1 lg:grid-cols-[1.55fr_1fr]">
        {/* Left column: Feeds */}
        <div className="min-w-0 border-b border-border p-4 sm:p-5 lg:border-r lg:border-b-0">
          <h3 className="text-[13px] font-semibold text-foreground">Feeds</h3>
          <p className="mt-1 mb-2.5 text-xs text-fg-secondary">
            Paste a feed or a site address. A site is searched for its feed. Weight changes how often a
            feed&apos;s stories lead. Muted feeds keep being fetched but are left out of the page.
          </p>

          <div className="flex flex-wrap items-center gap-2">
            <input
              type="url"
              aria-label="Feed or site URL"
              data-fp-add-feed-input
              placeholder="https://"
              value={feedUrl}
              disabled={readOnly || busyAction === 'add_feed'}
              onChange={(e) => setFeedUrl(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault()
                  void handleAddFeed()
                }
              }}
              className="h-8 min-w-[160px] flex-1 rounded-md border border-border bg-background px-2.5 text-xs text-foreground placeholder:text-fg-tertiary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:opacity-50 pointer-coarse:h-11 pointer-coarse:text-sm"
            />
            <Button
              type="button"
              size="sm"
              data-fp-add-feed-btn
              disabled={readOnly || !feedUrl.trim() || busyAction === 'add_feed'}
              onClick={() => void handleAddFeed()}
              className="h-8 px-3 text-xs pointer-coarse:min-h-11"
            >
              Add feed
            </Button>
            <input
              ref={fileInputRef}
              type="file"
              accept=".opml,.xml,text/xml,application/xml"
              data-fp-opml-input
              className="sr-only"
              onChange={(e) => void handleOpmlFileChange(e)}
            />
            <Button
              type="button"
              size="sm"
              variant="outline"
              data-fp-import-opml-btn
              disabled={readOnly || busyAction === 'import_opml'}
              onClick={() => fileInputRef.current?.click()}
              className="h-8 px-2.5 text-xs pointer-coarse:min-h-11"
            >
              Import OPML…
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              data-fp-export-opml-btn
              disabled={config.feeds.length === 0}
              onClick={handleExportOpml}
              className="h-8 px-2.5 text-xs pointer-coarse:min-h-11"
            >
              Export OPML
            </Button>
          </div>

          {lastImport && (
            <p data-fp-last-import className="mt-2 text-[11.5px] text-fg-secondary">
              Last import: {lastImport.total} feeds in{' '}
              <span className="font-mono text-[11px]">{lastImport.filename}</span> · {lastImport.skipped}{' '}
              already present, skipped · {lastImport.added} added
            </p>
          )}

          {/* Feeds list: desktop table + phone stacked cards */}
          <div className="mt-3">
            {config.feeds.length === 0 ? (
              <div
                data-fp-feeds-empty
                className="rounded-lg border border-dashed border-border px-4 py-6 text-center text-xs text-fg-secondary"
              >
                No feeds yet. Paste a feed or site URL above, or import an OPML file — your first edition starts streaming automatically once feeds are added.
              </div>
            ) : (
              <>
                {/* Phone card list (< 640px): fits 390px cleanly with zero horizontal clipping */}
                <div className="divide-y divide-border/80 sm:hidden">
                  {visibleFeeds.map((feed) => {
                    const { glyph, bgClass } = sourceGlyphStyle(feed.title || feed.url)
                    const badge = feedStatusBadge(feed)
                    return (
                      <div
                        key={`m-${feed.id}`}
                        className={cn('space-y-2 py-2.5 text-xs', feed.muted && 'opacity-55')}
                      >
                        <div className="flex items-start justify-between gap-2">
                          <div className="flex min-w-0 items-center gap-2">
                            <span
                              aria-hidden="true"
                              className={cn(
                                'inline-flex size-5 shrink-0 items-center justify-center rounded-[5px] text-[10px] font-bold text-primary-foreground',
                                bgClass,
                              )}
                            >
                              {glyph}
                            </span>
                            <div className="min-w-0">
                              <div className="truncate font-medium text-foreground">{feed.title}</div>
                              <div className="truncate text-[11px] text-fg-secondary">
                                {feedHostPath(feed.url)}
                              </div>
                            </div>
                          </div>
                          <span className="shrink-0 font-mono text-[11px] text-fg-secondary">
                            {feed.items_24h ?? 0} / 24h
                          </span>
                        </div>
                        <div className="flex flex-wrap items-center gap-2">
                          <span
                            className={cn(
                              'inline-flex h-4.5 items-center gap-1 rounded px-1.5 text-[10px] font-semibold tracking-wider uppercase whitespace-nowrap',
                              BADGE_TONE_CLASS[badge.tone],
                            )}
                          >
                            {badge.locked && <Lock className="size-2.5 shrink-0" aria-hidden="true" />}
                            {badge.label}
                          </span>
                          <div className="min-w-0 flex-1" />
                          <div
                            role="group"
                            aria-label={`Weight for ${feed.title}`}
                            className="inline-flex overflow-hidden rounded-md border border-border"
                          >
                            {WEIGHT_OPTIONS.map((opt) => {
                              const active = feed.weight === opt.value
                              return (
                                <button
                                  key={opt.value}
                                  type="button"
                                  aria-pressed={active}
                                  disabled={readOnly}
                                  onClick={() => void handleWeight(feed, opt.value)}
                                  className={cn(
                                    'px-2 py-1 text-[11px] transition-colors disabled:cursor-not-allowed pointer-coarse:min-h-9 pointer-coarse:px-2.5',
                                    active
                                      ? 'bg-primary font-medium text-primary-foreground'
                                      : 'bg-card text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                                  )}
                                >
                                  {opt.label}
                                </button>
                              )
                            })}
                          </div>
                          <button
                            type="button"
                            role="switch"
                            aria-checked={!feed.muted}
                            aria-label={`${feed.muted ? 'Unmute' : 'Mute'} ${feed.title}`}
                            disabled={readOnly}
                            onClick={() => void handleToggleMute(feed)}
                            className={cn(
                              'relative inline-flex h-5 w-9 shrink-0 items-center rounded-full border transition-colors disabled:cursor-not-allowed disabled:opacity-60 pointer-coarse:h-7 pointer-coarse:w-12',
                              !feed.muted ? 'border-success bg-success' : 'border-border bg-layer-2',
                            )}
                          >
                            <span
                              className={cn(
                                'inline-block size-3.5 rounded-full transition-transform pointer-coarse:size-5',
                                !feed.muted
                                  ? 'translate-x-4.5 bg-primary-foreground pointer-coarse:translate-x-5.5'
                                  : 'translate-x-0.5 bg-fg-tertiary',
                              )}
                            />
                          </button>
                        </div>
                      </div>
                    )
                  })}
                </div>

                {/* Desktop table (>= 640px) */}
                <div className="hidden overflow-x-auto sm:block">
                  <table className="w-full border-collapse text-xs">
                    <thead>
                      <tr className="border-b border-border text-left text-[11px] font-medium text-fg-secondary">
                        <th className="py-1.5 pr-2 font-medium whitespace-nowrap">Feed</th>
                        <th className="px-2 py-1.5 font-medium whitespace-nowrap">Status</th>
                        <th className="px-2 py-1.5 font-medium whitespace-nowrap">24 h</th>
                        <th className="px-2 py-1.5 font-medium whitespace-nowrap">Weight</th>
                        <th className="px-2 py-1.5 font-medium whitespace-nowrap">On</th>
                        <th className="py-1.5 pl-1 font-medium" aria-label="Actions" />
                      </tr>
                    </thead>
                    <tbody>
                      {visibleFeeds.map((feed) => {
                        const { glyph, bgClass } = sourceGlyphStyle(feed.title || feed.url)
                        const badge = feedStatusBadge(feed)
                        return (
                          <tr
                            key={feed.id}
                            data-fp-feed-row={feed.id}
                            data-fp-feed-muted={feed.muted ? 'true' : undefined}
                            className={cn(
                              'border-b border-border/80 align-middle transition-opacity',
                              feed.muted && 'opacity-55',
                            )}
                          >
                            <td className="py-2 pr-2">
                              <div className="flex items-center gap-2">
                                <span
                                  aria-hidden="true"
                                  className={cn(
                                    'inline-flex size-4.5 shrink-0 items-center justify-center rounded-[5px] text-[10px] font-bold text-primary-foreground',
                                    bgClass,
                                  )}
                                >
                                  {glyph}
                                </span>
                                <div className="min-w-0">
                                  <div className="truncate font-medium text-foreground">{feed.title}</div>
                                  <div className="truncate text-[11px] text-fg-secondary">
                                    {feedHostPath(feed.url)}
                                  </div>
                                </div>
                              </div>
                            </td>
                            <td className="px-2 py-2">
                              <span
                                className={cn(
                                  'inline-flex h-4.5 items-center gap-1 rounded px-1.5 text-[10px] font-semibold tracking-wider uppercase whitespace-nowrap',
                                  BADGE_TONE_CLASS[badge.tone],
                                )}
                              >
                                {badge.locked && <Lock className="size-2.5 shrink-0" aria-hidden="true" />}
                                {badge.label}
                              </span>
                            </td>
                            <td className="px-2 py-2 font-mono text-[11.5px] text-foreground whitespace-nowrap">
                              {feed.items_24h ?? 0}
                            </td>
                            <td className="px-2 py-2">
                              <div
                                role="group"
                                aria-label={`Weight for ${feed.title}`}
                                className="inline-flex overflow-hidden rounded-md border border-border"
                              >
                                {WEIGHT_OPTIONS.map((opt) => {
                                  const active = feed.weight === opt.value
                                  return (
                                    <button
                                      key={opt.value}
                                      type="button"
                                      data-fp-weight={opt.value}
                                      aria-pressed={active}
                                      disabled={readOnly}
                                      onClick={() => void handleWeight(feed, opt.value)}
                                      className={cn(
                                        'px-2 py-0.5 text-[11px] transition-colors disabled:cursor-not-allowed pointer-coarse:min-h-9 pointer-coarse:px-2.5',
                                        active
                                          ? 'bg-primary font-medium text-primary-foreground'
                                          : 'bg-card text-fg-secondary hover:bg-layer-2 hover:text-foreground',
                                      )}
                                    >
                                      {opt.label}
                                    </button>
                                  )
                                })}
                              </div>
                            </td>
                            <td className="px-2 py-2">
                              <button
                                type="button"
                                role="switch"
                                aria-checked={!feed.muted}
                                aria-label={`${feed.muted ? 'Unmute' : 'Mute'} ${feed.title}`}
                                data-fp-mute-toggle={feed.id}
                                disabled={readOnly}
                                onClick={() => void handleToggleMute(feed)}
                                className={cn(
                                  'relative inline-flex h-4.5 w-7.5 shrink-0 items-center rounded-full border transition-colors disabled:cursor-not-allowed disabled:opacity-60 pointer-coarse:h-7 pointer-coarse:w-12',
                                  !feed.muted
                                    ? 'border-success bg-success'
                                    : 'border-border bg-layer-2',
                                )}
                              >
                                <span
                                  className={cn(
                                    'inline-block size-3 rounded-full transition-transform pointer-coarse:size-5',
                                    !feed.muted
                                      ? 'translate-x-3.5 bg-primary-foreground pointer-coarse:translate-x-5.5'
                                      : 'translate-x-0.5 bg-fg-tertiary',
                                  )}
                                />
                              </button>
                            </td>
                            <td className="py-2 pl-1 text-right">
                              <DropdownMenu>
                                <DropdownMenuTrigger asChild>
                                  <button
                                    type="button"
                                    aria-label={`Actions for ${feed.title}`}
                                    data-fp-feed-menu={feed.id}
                                    disabled={readOnly}
                                    className="inline-flex size-6 items-center justify-center rounded-md text-fg-secondary hover:bg-layer-2 hover:text-foreground disabled:opacity-40 pointer-coarse:size-10"
                                  >
                                    <MoreHorizontal className="size-3.5" />
                                  </button>
                                </DropdownMenuTrigger>
                                <DropdownMenuContent align="end" className="w-40 text-xs">
                                  <DropdownMenuItem
                                    data-fp-feed-retry={feed.id}
                                    onSelect={() => void handleRetryFeed(feed)}
                                    className="pointer-coarse:min-h-11"
                                  >
                                    <RefreshCw className="mr-2 size-3.5" /> Retry now
                                  </DropdownMenuItem>
                                  <DropdownMenuItem
                                    data-fp-feed-remove={feed.id}
                                    onSelect={() => void handleRemoveFeed(feed)}
                                    className="text-danger focus:text-danger pointer-coarse:min-h-11"
                                  >
                                    <Trash2 className="mr-2 size-3.5" /> Remove
                                  </DropdownMenuItem>
                                </DropdownMenuContent>
                              </DropdownMenu>
                            </td>
                          </tr>
                        )
                      })}
                    </tbody>
                  </table>
                </div>
              </>
            )}
          </div>

          {hiddenFeedCount > 0 && (
            <div className="mt-2.5 text-[11.5px] text-fg-secondary">
              + {hiddenFeedCount} more {hiddenFeedCount === 1 ? 'feed' : 'feeds'} ·{' '}
              <button
                type="button"
                data-fp-show-all-feeds
                onClick={() => setShowAllFeeds(true)}
                className="font-medium text-fg-accent hover:underline pointer-coarse:py-1"
              >
                show all
              </button>
            </div>
          )}
        </div>

        {/* Right column: Brief, Model, Cadence, Budget */}
        <div className="flex min-w-0 flex-col gap-5 p-4 sm:p-5">
          {/* Editorial brief */}
          <div>
            <h3 className="text-[13px] font-semibold text-foreground">Editorial brief</h3>
            <p className="mt-1 mb-2 text-xs text-fg-secondary">
              What you care about. The editor uses this to choose and order stories. It can&apos;t add
              facts the feeds didn&apos;t publish.
            </p>
            <textarea
              aria-label="Editorial brief"
              data-fp-brief-input
              maxLength={BRIEF_MAX_CHARS}
              rows={4}
              value={briefDraft}
              disabled={readOnly}
              placeholder="I care about Rust, local-first software and space launches; skip celebrity news; prefer primary sources."
              onChange={(e) => setBriefDraft(e.target.value)}
              onBlur={() => void handleCommitBrief()}
              className="w-full resize-y rounded-lg border border-border bg-background px-2.5 py-2 text-xs leading-relaxed text-foreground placeholder:text-fg-tertiary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:opacity-60 pointer-coarse:text-sm"
            />
            <div className="mt-1 flex items-center justify-between text-[11.5px] text-fg-secondary">
              <span>
                {briefDraft !== config.brief && !readOnly && (
                  <button
                    type="button"
                    data-fp-brief-save
                    onClick={() => void handleCommitBrief()}
                    className="font-medium text-fg-accent hover:underline pointer-coarse:py-1"
                  >
                    Save brief
                  </button>
                )}
              </span>
              <span data-fp-brief-counter>
                {formatSpacedInt(briefDraft.length)} / {formatSpacedInt(BRIEF_MAX_CHARS)}
              </span>
            </div>
          </div>

          {/* Model picker */}
          <div>
            <h3 className="text-[13px] font-semibold text-foreground">Model</h3>
            <p className="mt-1 mb-2 text-xs text-fg-secondary">
              Runs only when a feed has something new. Estimated cost per edition at the current window (
              {windowItems} items).
            </p>
            <div
              role="radiogroup"
              aria-label="Edition model"
              data-fp-model-picker
              className="overflow-hidden rounded-lg border border-border"
            >
              {models.map((m) => {
                const value = m.isDefault ? null : m.id
                const selected = value === config.model
                const estUsd = estimateEditionCostUsd(
                  m,
                  windowItems,
                  config.limits.input_tokens,
                  config.limits.output_tokens,
                )
                return (
                  <button
                    key={m.id}
                    type="button"
                    role="radio"
                    aria-checked={selected}
                    data-fp-model-option={m.isDefault ? 'default' : m.id}
                    disabled={readOnly}
                    onClick={() => void handleSelectModel(value)}
                    className={cn(
                      'flex w-full items-center gap-2.5 border-b border-border px-2.5 py-2 text-left text-xs transition-colors last:border-b-0 disabled:cursor-not-allowed pointer-coarse:min-h-11',
                      selected ? 'bg-accent text-foreground' : 'bg-card text-foreground hover:bg-layer-1',
                    )}
                  >
                    <span
                      aria-hidden="true"
                      className={cn(
                        'size-3.5 shrink-0 rounded-full',
                        selected
                          ? 'border-[4px] border-primary bg-card'
                          : 'border-[1.5px] border-fg-tertiary bg-transparent',
                      )}
                    />
                    <span className="min-w-0 flex-1 truncate">
                      <span className="font-medium">{m.label}</span>
                      {m.note && <span className="text-fg-secondary"> {m.note}</span>}
                    </span>
                    <span className="shrink-0 font-mono text-[11.5px] text-foreground">
                      {formatEstCost(estUsd, m.local)}
                    </span>
                  </button>
                )
              })}
            </div>
          </div>

          {/* Cadence */}
          <div>
            <h3 className="text-[13px] font-semibold text-foreground">Cadence</h3>
            <div className="mt-2 grid grid-cols-[1fr_auto] items-center gap-x-2.5 gap-y-2 text-xs">
              <span className="text-foreground">Check feeds</span>
              <div className="flex items-center justify-end gap-1.5">
                <span data-fp-cadence-value className="sr-only">
                  {scheduleLabel}
                </span>
                <DeckIntervalPicker
                  intervalSecs={runtimeSummary?.interval_secs ?? activeScript?.interval_secs ?? 1800}
                  cron={runtimeSummary?.cron ?? activeScript?.schedule_cron ?? null}
                  disabled={readOnly || !onChangeSchedule}
                  title={`Check feeds (${scheduleLabel}) — click to change`}
                  onSelectInterval={async (secs) => {
                    if (!onChangeSchedule) return false
                    await onChangeSchedule(secs, null)
                    return true
                  }}
                />
              </div>

              <label htmlFor={`fp-min-gap-${deckId}`} className="text-foreground">
                Minimum gap between editions
              </label>
              <div className="flex items-center gap-1">
                <input
                  id={`fp-min-gap-${deckId}`}
                  type="number"
                  min={15}
                  max={1440}
                  data-fp-min-gap-input
                  disabled={readOnly}
                  value={minGapDraft}
                  onChange={(e) => setMinGapDraft(e.target.value)}
                  onBlur={() => {
                    const n = Math.max(15, Math.min(1440, Math.round(Number(minGapDraft) || 60)))
                    setMinGapDraft(String(n))
                    if (n !== config.limits.min_gap_min) void handleCommitLimits({ min_gap_min: n })
                  }}
                  className="w-20 rounded-md border border-border bg-background px-2 py-1 text-right font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:opacity-60 pointer-coarse:h-11"
                />
                <span className="font-mono text-[11px] text-fg-secondary">min</span>
              </div>

              <span className="text-foreground">Window</span>
              <span
                data-fp-window-value
                className="inline-flex items-center justify-end rounded-md border border-border bg-background px-2 py-1 font-mono text-xs text-foreground"
              >
                {config.limits.window_hours} h · ≤ {config.limits.max_items} items
              </span>
            </div>
            <p className="mt-2 text-[11.5px] text-fg-secondary">
              Feed checks use the deck&apos;s own schedule. Each feed is fetched at most every 15 min
              and honours its cache headers.
            </p>
          </div>

          {/* Budget */}
          <div>
            <h3 className="text-[13px] font-semibold text-foreground">Budget</h3>
            <div className="mt-2 grid grid-cols-[1fr_auto] items-center gap-x-2.5 gap-y-2 text-xs">
              <label htmlFor={`fp-usd-ed-${deckId}`} className="text-foreground">
                Per edition
              </label>
              <div className="flex items-center rounded-md border border-border bg-background px-2 py-0.5 font-mono text-xs">
                <span className="text-fg-secondary">$</span>
                <input
                  id={`fp-usd-ed-${deckId}`}
                  type="number"
                  step="0.01"
                  min="0.01"
                  max="5"
                  data-fp-usd-edition-input
                  disabled={readOnly}
                  value={usdEditionDraft}
                  onChange={(e) => setUsdEditionDraft(e.target.value)}
                  onBlur={() => {
                    const n = Math.max(0.01, Math.min(5, Number(usdEditionDraft) || 0.05))
                    setUsdEditionDraft(n.toFixed(2))
                    if (Math.abs(n - config.limits.usd_per_edition) > 0.0001) {
                      void handleCommitLimits({ usd_per_edition: n })
                    }
                  }}
                  className="w-14 bg-transparent text-right text-foreground focus-visible:outline-none disabled:opacity-60 pointer-coarse:h-10"
                />
              </div>

              <label htmlFor={`fp-usd-day-${deckId}`} className="text-foreground">
                Per day
              </label>
              <div className="flex items-center rounded-md border border-border bg-background px-2 py-0.5 font-mono text-xs">
                <span className="text-fg-secondary">$</span>
                <input
                  id={`fp-usd-day-${deckId}`}
                  type="number"
                  step="0.05"
                  min="0.05"
                  max="100"
                  data-fp-usd-day-input
                  disabled={readOnly}
                  value={usdDayDraft}
                  onChange={(e) => setUsdDayDraft(e.target.value)}
                  onBlur={() => {
                    const n = Math.max(0.05, Math.min(100, Number(usdDayDraft) || 0.5))
                    setUsdDayDraft(n.toFixed(2))
                    if (Math.abs(n - config.limits.usd_per_day) > 0.0001) {
                      void handleCommitLimits({ usd_per_day: n })
                    }
                  }}
                  className="w-14 bg-transparent text-right text-foreground focus-visible:outline-none disabled:opacity-60 pointer-coarse:h-10"
                />
              </div>

              <label htmlFor={`fp-ed-day-${deckId}`} className="text-foreground">
                Editions per day
              </label>
              <input
                id={`fp-ed-day-${deckId}`}
                type="number"
                min={1}
                max={96}
                data-fp-editions-day-input
                disabled={readOnly}
                value={editionsDayDraft}
                onChange={(e) => setEditionsDayDraft(e.target.value)}
                onBlur={() => {
                  const n = Math.max(1, Math.min(96, Math.round(Number(editionsDayDraft) || 24)))
                  setEditionsDayDraft(String(n))
                  if (n !== config.limits.editions_per_day) {
                    void handleCommitLimits({ editions_per_day: n })
                  }
                }}
                className="w-[74px] rounded-md border border-border bg-background px-2 py-1 text-right font-mono text-xs text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 disabled:opacity-60 pointer-coarse:h-11"
              />
            </div>

            <div className="mt-3 flex items-center justify-between text-xs">
              <span className="text-fg-secondary">Today</span>
              <span data-fp-spend-summary className="font-mono text-[11.5px] text-foreground">
                ${config.spend.usd.toFixed(2)} of ${spendCap.toFixed(2)} · {config.spend.editions}{' '}
                {config.spend.editions === 1 ? 'edition' : 'editions'}
              </span>
            </div>
            <div
              role="progressbar"
              aria-label="Today's front page spend"
              aria-valuenow={Math.round(spendPct)}
              aria-valuemin={0}
              aria-valuemax={100}
              className="mt-2 h-1.5 overflow-hidden rounded-full bg-layer-2"
            >
              <div
                className={cn('h-full rounded-full transition-all', spendMeterClass)}
                style={{ width: `${spendPct}%` }}
              />
            </div>
            <p className="mt-2 text-[11.5px] text-fg-secondary">
              At the cap, the last edition stays up and new items are listed under it. Feed checks
              continue. Only you can raise the daily cap.
            </p>
          </div>
        </div>
      </div>

      {/* Footer */}
      <div className="flex flex-wrap items-center gap-2.5 border-t border-border bg-layer-1 px-4 py-3 text-xs sm:px-5">
        <span
          className={cn(
            'inline-flex h-4.5 items-center rounded px-1.5 text-[10px] font-semibold tracking-wider uppercase',
            scriptStatus === 'approved' ? 'bg-success-bg text-success' : 'bg-warning-bg text-warning',
          )}
        >
          {scriptStatus.replaceAll('_', ' ')}
        </span>
        <span className="text-fg-secondary">
          Script rev {scriptRev} · uses <code className="font-mono text-[11px] text-foreground">feed_fetch</code>{' '}
          (read-only) and <code className="font-mono text-[11px] text-foreground">invoke</code> (read-only) ·
          daily cap enforced by theuth
        </span>
        <div className="min-w-0 flex-1" />
        <Button
          type="button"
          size="sm"
          variant="outline"
          data-fp-write-now-btn
          disabled={readOnly || busyAction === 'write_now'}
          onClick={() => void handleWriteNow()}
          className="h-7 px-3 text-xs pointer-coarse:min-h-11"
        >
          Write now
        </Button>
      </div>
    </section>
  )
}
