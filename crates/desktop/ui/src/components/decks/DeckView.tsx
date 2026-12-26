import { QueryClientContext } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import {
  AlertTriangle,
  Archive,
  ArchiveRestore,
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronRight,
  Code2,
  Copy,
  ExternalLink,
  Eye,
  Focus,
  History,
  Layers,
  Link2,
  MoreHorizontal,
  Palette,
  Pause,
  Pencil,
  Pin,
  PinOff,
  Play,
  Plus,
  Radio,
  RefreshCw,
  Server,
  Settings2,
  ShieldAlert,
  ShieldCheck,
  ShieldOff,
  Square,
  Trash2,
  X,
} from 'lucide-react'
import { type CSSProperties, type KeyboardEvent, useContext, useEffect, useMemo, useRef, useState } from 'react'
import type { DeckInteractContextValue } from '@/components/chat/surface/deck-context'
import { keepLibraryOrigin, useLibraryOrigin } from '@/components/library/origin'
import { keys as meshQueryKeys, useMesh } from '@/components/tasks/queries'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { type DeckAnchor, deckDeepLink } from '@/lib/deep-links'
import { engineLabel } from '@/lib/owner'
import { useConnection } from '@/store/connection'
import { SidebarLead } from '@/components/nav/SectionBand'
import { useInsideTile, useSetTileTitle } from '@/components/tiles/tile-context'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { useOptionalSidebar } from '@/components/ui/sidebar'
import { isMacDesktop } from '@/lib/hotkeys'
import { notify } from '@/lib/notify'
import { canPopout, isPopout, openPopout } from '@/lib/popout'
import { cornerPad } from '@/lib/sidebar-corner'
import { cn } from '@/lib/utils'
import { RpcError } from '@/rpc/client'
import { computeSectionBindReport } from './deck-bind'
import { DeckBindBadge, DeckBindInspectBar } from './DeckBindBadge'
import {
  deriveRuntimeSummary,
  formatAuthorName,
  formatCountdown,
  formatInterval,
  formatLivePillLabel,
  formatRelativeAge,
  formatSectionKind,
} from './deck-format'
import { DeckHtmlSection } from './DeckHtmlSection'
import { DeckIntervalPicker } from './DeckIntervalPicker'
import { DeckPinDialog } from './DeckPinDialog'
import { DeckNoteSection } from './deck-markdown'
import { DeckOpenUISection } from './DeckOpenUISection'
import { DeckModel3dSection, DeckSurfaceSection, lookupPath } from './DeckSurfaceSection'
import { FrontPageSettingsPanel } from './FrontPageSettingsPanel'
import {
  deckLimitsSet,
  deckScriptReapplyTemplate,
  type FrontPageConfigData,
  type FrontPageFeedRow,
  type FrontPageModelPricing,
  frontpageGet,
} from './frontpage-rpc'
import {
  deckControlAvailability,
  type DeckMeshStatus,
  type DeckSection,
  type RuntimeState,
  type RuntimeSummaryState,
  type ScriptRevision,
  type SectionBindReport,
  type SectionKind,
  type SectionRevision,
  type SourceHealthState,
  type TriggerSpec,
} from './types'
import {
  compareStreamOrder,
  type DeckLiveState,
  selectSectionDeckData,
  useDeckLive,
  useDecksList,
  useSetDeckPin,
} from './useDeckLive'

const SUMMARY_STATE_STYLE: Record<RuntimeSummaryState, { pill: string; dot: string }> = {
  live: { pill: 'bg-success/15 text-success', dot: 'bg-success animate-pulse' },
  paused: { pill: 'bg-warning/15 text-warning', dot: 'bg-warning' },
  stopped: { pill: 'bg-layer-2 text-fg-tertiary', dot: 'bg-fg-tertiary/60' },
  error: { pill: 'bg-danger/15 text-danger', dot: 'bg-danger' },
  pending_review: { pill: 'bg-warning/20 text-warning', dot: 'bg-warning' },
  idle: { pill: 'bg-info/15 text-info', dot: 'bg-info' },
}

const SOURCE_HEALTH_STYLE: Record<SourceHealthState, string> = {
  live: 'bg-success/15 text-success',
  stale: 'bg-warning/15 text-warning',
  offline: 'bg-danger/15 text-danger',
  replaying: 'bg-info/15 text-info',
}

export function formatLagMs(lagMs?: number | null): string {
  if (lagMs === null || lagMs === undefined || !Number.isFinite(lagMs)) return '—'
  const clamped = Math.max(0, Math.round(lagMs))
  if (clamped < 1000) return `${clamped}ms`
  if (clamped < 60_000) return `${(clamped / 1000).toFixed(1)}s`
  return `${Math.round(clamped / 1000)}s`
}

async function copyIdToClipboard(label: string, id: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(id)
    notify(`Copied ${label}`)
    return true
  } catch {
    notify.error(`Could not copy ${label}`)
    return false
  }
}

export type DeckMeshRoster = {
  self_id?: string
  self_name?: string
  peers?: readonly { id: string; name: string }[]
  quarantined?: readonly { id: string; name: string }[]
}

export function resolveDeckEngineName(
  engineId: string,
  roster?: DeckMeshRoster | null,
): { label: string; resolved: boolean } {
  if (!engineId) return { label: '?', resolved: false }
  if (roster?.self_id === engineId && roster.self_name?.trim()) {
    return { label: roster.self_name.trim(), resolved: true }
  }
  const peerName =
    roster?.peers?.find((p) => p.id === engineId)?.name?.trim() ||
    roster?.quarantined?.find((p) => p.id === engineId)?.name?.trim()
  if (peerName) return { label: peerName, resolved: true }
  return { label: engineLabel(engineId, []), resolved: false }
}

export type DeckMeshBarProps = {
  mesh: DeckMeshStatus
  hasLastSnapshot: boolean
  embedded?: boolean
  /** Optional pre-supplied mesh roster; defaults to live `useMesh()` when available. */
  meshRoster?: DeckMeshRoster | null
}

export function DeckMeshBar(props: DeckMeshBarProps) {
  const qc = useContext(QueryClientContext)
  const canUseLiveMesh = useConnection((s) => Boolean(s?.api && s?.discovery))
  if (props.meshRoster === undefined && qc && canUseLiveMesh) {
    return <DeckMeshBarWithMesh {...props} />
  }
  const cachedRoster =
    props.meshRoster !== undefined
      ? props.meshRoster
      : qc?.getQueryData<DeckMeshRoster>(meshQueryKeys.mesh)
  return <DeckMeshBarInner {...props} meshRoster={cachedRoster} />
}

function DeckMeshBarWithMesh(props: DeckMeshBarProps) {
  const { data } = useMesh()
  return <DeckMeshBarInner {...props} meshRoster={data} />
}

function DeckMeshBarInner({
  mesh,
  hasLastSnapshot,
  embedded = false,
  meshRoster,
}: {
  mesh: DeckMeshStatus
  hasLastSnapshot: boolean
  embedded?: boolean
  meshRoster?: DeckMeshRoster | null
}) {
  const [copied, setCopied] = useState(false)
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(
    () => () => {
      if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current)
    },
    [],
  )

  const showHomeRow = !mesh.is_home
  const pausedOffline = !mesh.home_online || mesh.execution_paused_reason === 'home_offline'
  const hasTopContent = showHomeRow || pausedOffline

  if (!hasTopContent && mesh.sources.length === 0) {
    return null
  }

  const homeEngine = resolveDeckEngineName(mesh.home_engine_id, meshRoster)
  const localEngine = resolveDeckEngineName(mesh.local_engine_id, meshRoster)

  const handleCopyHomeId = async () => {
    const ok = await copyIdToClipboard('home engine ID', mesh.home_engine_id)
    if (!ok) return
    setCopied(true)
    if (copyTimerRef.current !== null) clearTimeout(copyTimerRef.current)
    copyTimerRef.current = setTimeout(() => {
      copyTimerRef.current = null
      setCopied(false)
    }, 2000)
  }

  return (
    <div
      className={cn(
        'min-w-0 rounded-xl border border-border-subtle bg-layer-1/50 text-xs',
        embedded ? 'p-2' : 'px-3 py-2.5',
      )}
      data-deck-mesh-status
      data-deck-home-engine={mesh.home_engine_id}
      data-deck-is-home={mesh.is_home ? 'true' : 'false'}
      data-deck-home-online={mesh.home_online ? 'true' : 'false'}
    >
      {showHomeRow ? (
        <div className="flex min-w-0 flex-wrap items-center gap-2" data-deck-home-row>
          <span className="inline-flex min-w-0 max-w-full items-center gap-1.5 font-medium text-fg-primary">
            <Server className="size-3.5 shrink-0 text-fg-secondary" />
            <span className="shrink-0">Home:</span>
            <Popover>
              <PopoverTrigger asChild>
                <button
                  type="button"
                  data-deck-home-engine-button
                  title={`Home engine ID: ${mesh.home_engine_id}`}
                  aria-label={`Home engine ${homeEngine.label}. Show and copy engine ID`}
                  className={cn(
                    'inline-flex min-w-0 max-w-full cursor-pointer items-center gap-1 rounded bg-layer-2 px-1.5 py-0.5 text-[11px] font-medium text-fg-primary transition-colors hover:bg-layer-2/80 focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-fg-accent',
                    !homeEngine.resolved && 'font-mono',
                  )}
                >
                  <span className="truncate">{homeEngine.label}</span>
                </button>
              </PopoverTrigger>
              <PopoverContent
                align="start"
                sideOffset={6}
                collisionPadding={12}
                className="w-64 max-w-[calc(100vw-1.5rem)] p-3 text-xs sm:w-72"
                data-deck-home-engine-popover
              >
                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <span className="min-w-0 truncate font-medium text-fg-primary">
                      {homeEngine.resolved ? homeEngine.label : 'Home engine'}
                    </span>
                    <span className="shrink-0 text-[10px] text-fg-tertiary">Engine ID</span>
                  </div>
                  <div className="flex items-start gap-1.5 rounded-md border border-border-subtle bg-layer-1 px-2 py-1.5">
                    <code
                      className="min-w-0 flex-1 break-all font-mono text-[11px] text-fg-secondary select-all"
                      data-deck-home-engine-id
                    >
                      {mesh.home_engine_id}
                    </code>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      className="h-6 shrink-0 px-1.5 text-[11px] text-fg-secondary hover:text-fg-primary"
                      aria-label="Copy home engine ID"
                      data-deck-home-engine-copy
                      onClick={() => void handleCopyHomeId()}
                    >
                      {copied ? (
                        <>
                          <Check className="size-3 text-success" /> Copied
                        </>
                      ) : (
                        <>
                          <Copy className="size-3" /> Copy
                        </>
                      )}
                    </Button>
                  </div>
                </div>
              </PopoverContent>
            </Popover>
          </span>
          <span className="shrink-0 rounded bg-layer-2 px-1.5 py-0.5 font-mono text-[10px] text-fg-tertiary">
            home e{mesh.home_epoch}
          </span>
          <span
            className="inline-flex min-w-0 max-w-full items-center rounded-full bg-info/15 px-2 py-0.5 text-[10px] font-medium text-info"
            title={`Local engine ID: ${mesh.local_engine_id}`}
          >
            <span className="truncate">viewer ({localEngine.label})</span>
          </span>
          {pausedOffline && (
            <span
              className="inline-flex items-center gap-1 rounded-full bg-warning/15 px-2 py-0.5 text-[10px] font-medium text-warning"
              data-deck-home-offline
            >
              <AlertTriangle className="size-3 shrink-0" />
              home offline — execution paused{hasLastSnapshot ? ' (last-good Deck visible)' : ''}
            </span>
          )}
          {!pausedOffline && (
            <span className="text-[11px] text-fg-tertiary" data-deck-remote-readonly>
              Read-only viewer · runtime and triggers execute on home engine
            </span>
          )}
        </div>
      ) : pausedOffline ? (
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <span
            className="inline-flex items-center gap-1 rounded-full bg-warning/15 px-2 py-0.5 text-[10px] font-medium text-warning"
            data-deck-home-offline
          >
            <AlertTriangle className="size-3 shrink-0" />
            home offline — execution paused{hasLastSnapshot ? ' (last-good Deck visible)' : ''}
          </span>
        </div>
      ) : null}

      {mesh.sources.length > 0 && (
        <div className={cn('flex flex-wrap gap-1.5', hasTopContent && 'mt-2')} data-deck-mesh-sources>
          {mesh.sources.map((src) => (
            <div
              key={src.source_id}
              data-deck-source={src.source_id}
              data-deck-source-health={src.health}
              className="flex flex-wrap items-center gap-1.5 rounded-lg border border-border-subtle bg-background/70 px-2 py-1 text-[11px]"
            >
              <Radio className="size-3 text-fg-tertiary" />
              <span className="font-medium text-fg-primary">{src.label || src.source_id}</span>
              <span
                className={cn(
                  'rounded-full px-1.5 py-0.5 text-[10px] font-medium',
                  SOURCE_HEALTH_STYLE[src.health],
                )}
              >
                {src.health}
              </span>
              <span className="font-mono text-[10px] text-fg-tertiary">
                {src.engine_id} · e{src.last_epoch} #{src.last_seq}
              </span>
              {src.lag_ms != null && (
                <span className="font-mono text-[10px] text-fg-tertiary" data-deck-source-lag={src.source_id}>
                  lag {formatLagMs(src.lag_ms)}
                </span>
              )}
              {(src.spool_depth > 0 || src.dropped_count > 0) && (
                <span className="font-mono text-[10px] text-warning" data-deck-source-spool={src.source_id}>
                  spool {src.spool_depth}
                  {src.dropped_count > 0 ? ` · dropped ${src.dropped_count}` : ''}
                </span>
              )}
              {src.last_error && (
                <span className="max-w-60 truncate text-[10px] text-danger" data-deck-source-error={src.source_id}>
                  err: {src.last_error}
                </span>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

/**
 * Extracts a section's subscribed slice from live/snapshot `activeData`.
 * When `dataKey` is explicitly set and absent in `activeData`, returns `null` rather than
 * leaking the entire Deck payload into a scoped section.
 */
export function sectionPayload(activeData: unknown, dataKey?: string | null): unknown {
  if (!dataKey) return activeData
  const sub = lookupPath(activeData, dataKey)
  return sub === undefined ? null : sub
}

function isConflictError(err: unknown): boolean {
  const code =
    err instanceof RpcError
      ? err.code
      : typeof err === 'object' && err !== null && 'code' in err
        ? (err as { code?: unknown }).code
        : undefined
  if (code !== -32010) return false
  const data =
    err instanceof RpcError
      ? err.data
      : typeof err === 'object' && err !== null && 'data' in err
        ? (err as { data?: unknown }).data
        : undefined
  if (typeof data !== 'object' || data === null) return false
  const rec = data as Record<string, unknown>
  return typeof rec.section_id === 'string' && typeof rec.actual_rev === 'number'
}

function formatScriptSchedule(script: ScriptRevision): string {
  const parts: string[] = []
  if (script.interval_secs != null) {
    parts.push(formatInterval(script.interval_secs) ?? `every ${script.interval_secs}s`)
  }
  if (script.schedule_cron) parts.push(`cron: ${script.schedule_cron}`)
  return parts.length > 0 ? parts.join(' · ') : 'manual / on-demand'
}

const TRIGGER_OP_LABEL: Record<TriggerSpec['op'], string> = {
  gt: '>',
  gte: '>=',
  lt: '<',
  lte: '<=',
  eq: '==',
  ne: '!=',
  is_true: 'is true',
  is_false: 'is false',
}

function formatTriggerCondition(t: TriggerSpec): string {
  const op = TRIGGER_OP_LABEL[t.op] ?? t.op
  const cond =
    t.op === 'is_true' || t.op === 'is_false'
      ? `${t.metric} ${op}`
      : `${t.metric} ${op} ${String(t.threshold ?? '')}`
  const clauses: string[] = []
  if (t.source_id) clauses.push(`source ${t.source_id}`)
  if (t.min_samples > 1) clauses.push(`min ${t.min_samples} samples`)
  if (t.sustain_secs > 0) clauses.push(`sustain ${t.sustain_secs}s`)
  if (t.reset_threshold !== undefined && t.reset_threshold !== null) {
    clauses.push(`reset ${String(t.reset_threshold)}`)
  }
  if (t.cooldown_secs > 0) clauses.push(`cooldown ${t.cooldown_secs}s`)
  if (t.reset_mode === 'cooldown_only') clauses.push('cooldown-only')
  return clauses.length > 0 ? `${cond} (${clauses.join(', ')})` : cond
}

function formatHistoryTime(at: number): string {
  return formatRelativeAge(at) ?? '—'
}

const DEFAULT_FRONTPAGE_MODELS: readonly FrontPageModelPricing[] = [
  {
    id: 'default',
    label: 'Default',
    note: '· my subagent model',
    isDefault: true,
    inputPerMillionUsd: 1.0,
    outputPerMillionUsd: 5.0,
  },
]

function extractFrontPageConfig(
  activeData: unknown,
  activeScript: ScriptRevision | null | undefined,
): FrontPageConfigData | null {
  const hasFrontpageActions = Boolean(
    activeScript?.declared_actions?.some((a) => a.name === 'add_feed' || a.name === 'set_brief'),
  )
  const root = activeData && typeof activeData === 'object' ? (activeData as Record<string, unknown>) : null
  const cfg = root?.config && typeof root.config === 'object' ? (root.config as Record<string, unknown>) : null
  if (!hasFrontpageActions && !Array.isArray(cfg?.feeds)) return null

  const rawFeeds = Array.isArray(cfg?.feeds) ? (cfg.feeds as Array<Record<string, unknown>>) : []
  const feeds: FrontPageFeedRow[] = rawFeeds.map((f, idx) => ({
    id: typeof f.id === 'string' && f.id ? f.id : `feed-${idx + 1}`,
    url: typeof f.url === 'string' ? f.url : '',
    title: typeof f.title === 'string' && f.title ? f.title : typeof f.url === 'string' ? f.url : 'Feed',
    weight: f.weight === 'less' || f.weight === 'more' ? f.weight : 'normal',
    muted: Boolean(f.muted),
    outcome: typeof f.outcome === 'string' ? f.outcome : 'ok',
    summary_only: Boolean(f.summary_only),
    items_24h: typeof f.items_24h === 'number' ? f.items_24h : 0,
    fail_count: typeof f.fail_count === 'number' ? f.fail_count : 0,
    next_try_at: typeof f.next_try_at === 'string' ? f.next_try_at : null,
    dead_since: typeof f.dead_since === 'string' ? f.dead_since : null,
    moved_to: typeof f.moved_to === 'string' ? f.moved_to : null,
  }))
  const rawLimits =
    cfg?.limits && typeof cfg.limits === 'object' ? (cfg.limits as Record<string, unknown>) : {}
  const rawWindow =
    cfg?.window && typeof cfg.window === 'object' ? (cfg.window as Record<string, unknown>) : {}
  const rawSpend =
    root?.spend && typeof root.spend === 'object' ? (root.spend as Record<string, unknown>) : {}

  return {
    feeds,
    model: typeof cfg?.model === 'string' && cfg.model ? cfg.model : null,
    brief: typeof cfg?.brief === 'string' ? cfg.brief : '',
    limits: {
      input_tokens: typeof rawLimits.input_tokens === 'number' ? rawLimits.input_tokens : 30_000,
      output_tokens: typeof rawLimits.output_tokens === 'number' ? rawLimits.output_tokens : 2_500,
      usd_per_edition: typeof rawLimits.usd_per_edition === 'number' ? rawLimits.usd_per_edition : 0.05,
      usd_per_day: typeof rawLimits.usd_per_day === 'number' ? rawLimits.usd_per_day : 0.5,
      editions_per_day: typeof rawLimits.editions_per_day === 'number' ? rawLimits.editions_per_day : 24,
      min_gap_min: typeof cfg?.min_gap_min === 'number' ? cfg.min_gap_min : 60,
      window_hours: typeof rawWindow.hours === 'number' ? rawWindow.hours : 48,
      max_items: typeof rawWindow.max_items === 'number' ? rawWindow.max_items : 150,
    },
    spend: {
      day: typeof rawSpend.day === 'string' ? rawSpend.day : '',
      usd: typeof rawSpend.usd === 'number' ? rawSpend.usd : 0,
      editions: typeof rawSpend.editions === 'number' ? rawSpend.editions : 0,
      cap_usd:
        typeof rawSpend.cap_usd === 'number'
          ? rawSpend.cap_usd
          : typeof rawLimits.usd_per_day === 'number'
            ? rawLimits.usd_per_day
            : 0.5,
    },
    window_item_count: typeof cfg?.window_item_count === 'number' ? cfg.window_item_count : undefined,
    last_import:
      cfg?.last_import && typeof cfg.last_import === 'object'
        ? (cfg.last_import as FrontPageConfigData['last_import'])
        : null,
  }
}

/** Detect whether a Deck was created from the built-in `front-page` template, even when no local script or snapshot exists yet. */
function isFrontPageTemplateDeck(
  sections: DeckSection[],
  frontpageConfig: FrontPageConfigData | null,
): boolean {
  if (frontpageConfig) return true
  return sections.some((s) => {
    if (s.kind === 'note') {
      return /\{\{\s*(?:page\.(?:masthead_md|lead_md|stories_md|briefs_md|banner_md)|raw\.also_md)\b/.test(
        s.content,
      )
    }
    if (s.kind === 'json_render') {
      return s.content.includes('"sources.table"') || s.content.includes('"write_now"')
    }
    return false
  })
}

function SectionItem({
  deckId,
  deckTitle,
  section,
  index,
  total,
  focused,
  embedded,
  pinned,
  interactive,
  inspectMode,
  sectionData,
  bindReport,
  lastFrameAt,
  htmlStatus,
  activeScript,
  interactCtx,
  highlightedAnchor,
  state,
}: {
  deckId: string
  deckTitle?: string
  section: DeckSection
  index: number
  total: number
  focused: boolean
  embedded: boolean
  pinned: boolean
  interactive: boolean
  inspectMode: boolean
  sectionData: unknown
  bindReport: SectionBindReport
  lastFrameAt: string | null
  htmlStatus: { state: string; last_frame_at: string | null; error: string | null }
  activeScript: ScriptRevision | null
  interactCtx: DeckInteractContextValue
  highlightedAnchor?: DeckAnchor | null
  state: DeckLiveState
}) {
  const [editing, setEditing] = useState(false)
  const [editBaseRev, setEditBaseRev] = useState<number | null>(null)
  const [draftTitle, setDraftTitle] = useState(section.title)
  const [draftContent, setDraftContent] = useState(section.content)
  const [saving, setSaving] = useState(false)
  const [conflictMessage, setConflictMessage] = useState<string | null>(null)
  const [mutating, setMutating] = useState(false)
  const [historyOpen, setHistoryOpen] = useState(false)
  const [history, setHistory] = useState<SectionRevision[] | null>(null)

  const slicedData = useMemo(
    () => sectionPayload(sectionData, section.data_key),
    [sectionData, section.data_key],
  )

  const span = Math.max(1, Math.min(12, section.col_span || 12))
  const updatedAge = formatRelativeAge(section.updated_at)
  const updatedBy = formatAuthorName(section.updated_by)

  const startEdit = () => {
    setEditBaseRev(section.rev)
    setDraftTitle(section.title)
    setDraftContent(section.content)
    setConflictMessage(null)
    setEditing(true)
  }

  const cancelEdit = () => {
    setEditing(false)
    setEditBaseRev(null)
    setConflictMessage(null)
  }

  const reloadLatestIntoEditor = () => {
    setEditBaseRev(section.rev)
    setDraftTitle(section.title)
    setDraftContent(section.content)
    setConflictMessage(null)
  }

  const saveEdit = async (overrideBaseRev?: number) => {
    setSaving(true)
    setConflictMessage(null)
    const baseRev = overrideBaseRev ?? editBaseRev ?? section.rev
    try {
      await state.sectionPatch({
        section_id: section.id,
        expected_rev: baseRev,
        title: draftTitle,
        content: draftContent,
        summary: 'edited in Deck UI',
      })
      setEditing(false)
      setEditBaseRev(null)
      setConflictMessage(null)
    } catch (e) {
      if (isConflictError(e)) {
        setConflictMessage(
          e instanceof Error
            ? e.message
            : `Section changed while you were editing Revision ${baseRev}.`,
        )
        void state.refetch()
      } else {
        notify.error(e instanceof Error ? e.message : String(e))
      }
    } finally {
      setSaving(false)
    }
  }

  const handleMove = async (toIndex: number) => {
    if (mutating) return
    setMutating(true)
    try {
      await state.sectionMove(section.id, toIndex)
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    } finally {
      setMutating(false)
    }
  }

  const handleArchive = async () => {
    if (mutating) return
    setMutating(true)
    try {
      await state.sectionArchive(section.id, true, section.rev)
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    } finally {
      setMutating(false)
    }
  }

  const handleFocus = async () => {
    if (mutating) return
    setMutating(true)
    try {
      await state.focusSection(focused ? null : section.id)
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    } finally {
      setMutating(false)
    }
  }

  const toggleHistory = async () => {
    if (historyOpen) {
      setHistoryOpen(false)
      return
    }
    try {
      const revs = await state.sectionHistory(section.id)
      setHistory(revs)
      setHistoryOpen(true)
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    }
  }

  const activeBaseRev = editBaseRev ?? section.rev
  const editHasRemoteChange = editing && editBaseRev !== null && section.rev !== editBaseRev

  return (
    <section
      data-deck-section={section.id}
      data-deck-section-kind={section.kind}
      style={!embedded ? ({ '--deck-span': String(span) } as CSSProperties) : undefined}
      className={cn(
        'group/section flex min-w-0 flex-col rounded-xl border bg-layer-1/60 transition-colors',
        !embedded && 'col-span-12 md:[grid-column:span_var(--deck-span)_/_span_var(--deck-span)]',
        focused ? 'border-fg-accent ring-1 ring-fg-accent/40' : 'border-border-subtle',
        embedded ? 'p-2.5' : 'p-4',
      )}
    >
      <header className="mb-2.5 flex items-center gap-2">
        <h3 className="min-w-0 flex-1 truncate text-xs font-semibold text-fg-primary">
          {section.title || 'Untitled section'}
        </h3>

        <DeckBindBadge report={bindReport} inspectMode={inspectMode} />

        {!embedded && (
          <span
            className={cn(
              'hidden shrink-0 text-[10px] text-fg-tertiary transition-opacity sm:inline',
              inspectMode ? 'opacity-100' : 'opacity-0 group-hover/section:opacity-100',
            )}
          >
            Revision {section.rev} · {updatedBy}
            {updatedAge ? ` · ${updatedAge}` : ''}
          </span>
        )}

        {!embedded && (
          <div className="flex items-center gap-0.5">
            <button
              type="button"
              aria-label={focused ? `Unfocus ${section.title}` : `Focus ${section.title}`}
              aria-pressed={focused}
              disabled={mutating}
              className={cn(
                'rounded p-1 hover:bg-layer-2 hover:text-fg-primary disabled:opacity-40',
                focused
                  ? 'text-fg-accent'
                  : 'text-fg-tertiary opacity-0 group-hover/section:opacity-100 focus:opacity-100',
              )}
              onClick={() => void handleFocus()}
            >
              <Focus className="size-3.5" />
            </button>
            <button
              type="button"
              aria-label={`Edit ${section.title}`}
              className="rounded p-1 text-fg-tertiary opacity-0 hover:bg-layer-2 hover:text-fg-primary group-hover/section:opacity-100 focus:opacity-100"
              onClick={editing ? cancelEdit : startEdit}
            >
              <Pencil className="size-3.5" />
            </button>
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  aria-label={`More actions for ${section.title}`}
                  className="rounded p-1 text-fg-tertiary opacity-0 hover:bg-layer-2 hover:text-fg-primary group-hover/section:opacity-100 focus:opacity-100 data-[state=open]:opacity-100"
                >
                  <MoreHorizontal className="size-3.5" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end">
                <DropdownMenuItem onSelect={() => void toggleHistory()}>
                  <History /> Revision history
                </DropdownMenuItem>
                {index > 0 && (
                  <DropdownMenuItem disabled={mutating} onSelect={() => void handleMove(index - 1)}>
                    <ArrowUp /> Move earlier
                  </DropdownMenuItem>
                )}
                {index < total - 1 && (
                  <DropdownMenuItem disabled={mutating} onSelect={() => void handleMove(index + 1)}>
                    <ArrowDown /> Move later
                  </DropdownMenuItem>
                )}
                <DropdownMenuItem onSelect={() => void copyIdToClipboard('section link', deckDeepLink(deckId, section.id))}>
                  <Link2 /> Copy link
                </DropdownMenuItem>
                <DropdownMenuItem onSelect={() => void copyIdToClipboard('section ID', section.id)}>
                  <Copy /> Copy ID
                </DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem variant="destructive" disabled={mutating} onSelect={() => void handleArchive()}>
                  <Archive /> Archive section
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          </div>
        )}
      </header>

      {inspectMode && !embedded && <DeckBindInspectBar report={bindReport} />}

      {editing ? (
        <div className="space-y-2">
          {(conflictMessage || editHasRemoteChange) && (
            <div
              className="space-y-1.5 rounded-md border border-warning/40 bg-warning/10 px-2.5 py-2 text-[11px] text-warning"
              data-deck-edit-conflict
            >
              <p>
                {conflictMessage ??
                  `Section updated concurrently to Revision ${section.rev} while you were editing Revision ${editBaseRev}. Saving will verify against Revision ${editBaseRev}.`}
              </p>
              <div className="flex flex-wrap items-center gap-1.5">
                <Button
                  size="sm"
                  variant="outline"
                  data-deck-conflict-reload
                  disabled={saving}
                  onClick={reloadLatestIntoEditor}
                >
                  Reload latest (Revision {section.rev})
                </Button>
                <Button
                  size="sm"
                  variant="destructive"
                  data-deck-conflict-overwrite
                  disabled={saving}
                  onClick={() => {
                    setEditBaseRev(section.rev)
                    void saveEdit(section.rev)
                  }}
                >
                  Overwrite with my changes
                </Button>
              </div>
            </div>
          )}
          <input
            aria-label="Section title"
            value={draftTitle}
            onChange={(e) => setDraftTitle(e.target.value)}
            className="w-full rounded-md border border-border-subtle bg-background px-2 py-1 text-xs"
          />
          <textarea
            aria-label="Section content"
            rows={section.kind === 'note' ? 6 : 10}
            value={draftContent}
            onChange={(e) => setDraftContent(e.target.value)}
            className="w-full rounded-md border border-border-subtle bg-background p-2 font-mono text-xs"
          />
          <div className="flex items-center justify-end gap-1.5">
            <Button size="sm" variant="ghost" onClick={cancelEdit}>
              Cancel
            </Button>
            <Button size="sm" disabled={saving} onClick={() => void saveEdit()}>
              Save (Revision {activeBaseRev} → {activeBaseRev + 1})
            </Button>
          </div>
        </div>
      ) : section.kind === 'openui' ? (
        <DeckOpenUISection
          deckId={deckId}
          sectionId={section.id}
          source={section.content}
          dataKey={section.data_key}
          data={slicedData}
          dataVersion={state.dataVersion}
          lastFrameAt={lastFrameAt}
          runtime={state.runtime}
          activeScript={activeScript}
          pinned={pinned}
          interactive={interactive}
          invokeAction={state.invokeAction}
        />
      ) : section.kind === 'model_3d' ? (
        <DeckModel3dSection
          sectionId={section.id}
          template={section.content}
          data={sectionData}
          dataKey={section.data_key}
          height={section.height}
          bare={embedded}
        />
      ) : section.kind === 'json_render' ? (
        <DeckSurfaceSection
          sectionId={section.id}
          template={section.content}
          data={sectionData}
          dataKey={section.data_key}
          context={interactCtx}
          bare={embedded}
        />
      ) : section.kind === 'html' ? (
        <DeckHtmlSection
          sectionId={section.id}
          title={section.title}
          html={section.content}
          data={slicedData}
          status={htmlStatus}
          maxHeight={section.height}
          compact={embedded}
          pinned={pinned}
          interactive={interactive}
          onAction={
            pinned || !interactive
              ? undefined
              : (a, args, opts) => state.invokeAction(a, args, opts)
          }
        />
      ) : (
        <DeckNoteSection
          content={section.content}
          data={slicedData}
          deckId={deckId}
          deckTitle={deckTitle}
          highlightedAnchor={highlightedAnchor}
        />
      )}

      {historyOpen && history && (
        <div className="mt-2.5 rounded-lg border border-border-subtle bg-background/80 p-2.5 text-[11px]">
          <div className="mb-1.5 flex items-center justify-between font-medium text-fg-secondary">
            <span>Revision history ({history.length})</span>
            <button type="button" onClick={() => setHistoryOpen(false)} aria-label="Close history">
              <X className="size-3.5" />
            </button>
          </div>
          <ul className="max-h-36 space-y-1 overflow-y-auto">
            {history
              .slice()
              .reverse()
              .map((h) => (
                <li key={h.rev} className="flex items-baseline justify-between gap-2 text-fg-tertiary">
                  <span>
                    <strong className="text-fg-primary">Revision {h.rev}</strong> · {h.summary || 'Updated'} ·{' '}
                    {formatAuthorName(h.by)}
                  </span>
                  <span className="shrink-0">{formatHistoryTime(h.at)}</span>
                </li>
              ))}
          </ul>
        </div>
      )}
    </section>
  )
}

export type DeckViewProps = {
  deckId: string
  /** Optional focused section id/alias (used by whiteboard cards). */
  section?: string
  /** Optional `#<section>` deep-link fragment: scrolls the matching section into view and highlights it. */
  hashSection?: string
  /** 249 §9.3: optional front-page sub-path anchor (`/decks/<deck>/(editions|stories|items)/…`). */
  frontpageAnchor?: DeckAnchor | null
  /** Optional pinned durable snapshot id (used by whiteboard cards). */
  snapshotId?: string
  /** Compact embedded mode (e.g., whiteboard card). */
  embedded?: boolean
  /** Whether mutating section controls are active (defaults to `!embedded`, always disabled when pinned). */
  interactive?: boolean
  /** Omit the full-page title bar (used inside `CardSheet`, which supplies its own header). */
  hideHeader?: boolean
  /** Optional pre-supplied live state (used in unit tests). */
  liveState?: DeckLiveState
}

/**
 * Shared collaborative Deck renderer used by both the full-page `/decks/$id` route
 * and embedded whiteboard Deck cards.
 */
export function DeckView(props: DeckViewProps) {
  if (props.liveState) {
    return <DeckViewInner {...props} state={props.liveState} />
  }
  return <DeckViewLive {...props} />
}

function DeckViewLive(props: DeckViewProps) {
  const state = useDeckLive(props.deckId, props.snapshotId)
  return <DeckViewInner {...props} state={state} />
}

function DeckViewInner({
  deckId,
  section,
  hashSection,
  frontpageAnchor = null,
  snapshotId,
  embedded = false,
  interactive,
  hideHeader = false,
  state,
}: DeckViewProps & { state: DeckLiveState }) {
  const sidebar = useOptionalSidebar()
  const insideTile = useInsideTile()
  // Opened from the Library: the shell's Library band sits above this header and carries the sidebar toggle and corner inset.
  const fromLibrary = useLibraryOrigin()
  const setTileTitle = useSetTileTitle()
  const mac = isMacDesktop()

  const [showScript, setShowScript] = useState(false)
  const [showFrontpageSettings, setShowFrontpageSettings] = useState(false)
  const [highlightedAnchor, setHighlightedAnchor] = useState<DeckAnchor | null>(null)
  const [agedOutNotice, setAgedOutNotice] = useState<string | null>(null)
  const [showAdd, setShowAdd] = useState(false)
  const [showArchived, setShowArchived] = useState(false)
  const [inspectMode, setInspectMode] = useState(false)
  const [editingTitle, setEditingTitle] = useState<string | null>(null)
  const [newKind, setNewKind] = useState<SectionKind>('note')
  const [newTitle, setNewTitle] = useState('')
  const [newSpan, setNewSpan] = useState(6)
  const [newContent, setNewContent] = useState('')
  const [scriptActionBusy, setScriptActionBusy] = useState(false)
  const [reapplyBusy, setReapplyBusy] = useState(false)
  const [approvalBusy, setApprovalBusy] = useState(false)
  const [restoringId, setRestoringId] = useState<string | null>(null)
  const [deletingId, setDeletingId] = useState<string | null>(null)
  const [purgingArchived, setPurgingArchived] = useState(false)
  const [confirmPurge, setConfirmPurge] = useState(false)
  const [trustConfirmOpen, setTrustConfirmOpen] = useState(false)
  const [trustBusy, setTrustBusy] = useState(false)
  const [nowMs, setNowMs] = useState(() => Date.now())
  const queryClient = useContext(QueryClientContext)
  const hasQueryClient = Boolean(queryClient)

  const detail = state.detail
  const rt = state.runtime
  const latestPending = detail?.pending_script ?? null

  const latestFrameAt =
    state.liveFrame?.emitted_at ??
    state.lastSnapshot?.created_at ??
    rt?.last_ok_at ??
    null

  const runtimeSummary = useMemo(
    () => deriveRuntimeSummary(detail, rt, latestFrameAt),
    [detail, rt, latestFrameAt],
  )

  // Live relative-time & next-run countdown ticker (1s) when viewing a full live Deck with timestamps.
  const shouldTick =
    !embedded &&
    !snapshotId &&
    Boolean(runtimeSummary.last_frame_at || runtimeSummary.next_run_at)

  useEffect(() => {
    if (!shouldTick) return
    const id = setInterval(() => setNowMs(Date.now()), 1000)
    return () => clearInterval(id)
  }, [shouldTick])

  // Freeze the pending revision + canonical digest when the user starts reviewing it so a
  // newly proposed revision can NEVER silently swap underneath an in-progress click (B3 TOCTOU).
  const [reviewedPending, setReviewedPending] = useState<ScriptRevision | null>(() => latestPending)

  const autoOpenedSettingsForRef = useRef<string | null>(null)

  useEffect(() => {
    setReviewedPending(null)
    setTrustConfirmOpen(false)
    setEditingTitle(null)
    setConfirmPurge(false)
    setShowFrontpageSettings(false)
    autoOpenedSettingsForRef.current = null
  }, [deckId])

  useEffect(() => {
    if (!latestPending) {
      setReviewedPending(null)
      return
    }
    setReviewedPending((prev) => {
      if (!prev || prev.deck_id !== deckId) return latestPending
      return prev
    })
  }, [deckId, latestPending])

  // Sync window/document title in standalone full-page view (H12).
  useEffect(() => {
    if (embedded || insideTile || hideHeader || !detail) return
    document.title = detail.doc.title || 'Decks'
  }, [embedded, insideTile, hideHeader, detail])

  // Sync live Deck title to enclosing ViewTile header/props instead of generic "Decks".
  useEffect(() => {
    if (!insideTile || embedded || !detail?.doc.title) return
    setTileTitle?.(detail.doc.title)
  }, [insideTile, embedded, detail?.doc.title, setTileTitle])

  const hashMatchedSectionId = useMemo(() => {
    if (!hashSection || !detail) return null
    const hit = detail.doc.sections.find((s) => s.id === hashSection || s.alias === hashSection)
    return hit?.id ?? null
  }, [hashSection, detail])

  useEffect(() => {
    if (!hashMatchedSectionId || typeof document === 'undefined') return
    const escaped =
      typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
        ? CSS.escape(hashMatchedSectionId)
        : hashMatchedSectionId.replace(/["\\]/g, '\\$&')
    const target = document.querySelector(`[data-deck-section="${escaped}"]`)
    if (target && typeof target.scrollIntoView === 'function') {
      target.scrollIntoView({ behavior: 'smooth', block: 'nearest' })
    }
  }, [hashMatchedSectionId])

  // 249 §9.3 & P3-7: deep-link anchor focuses the matching story/item/edition, highlights it for 2 s,
  // or shows the aged-out notice when no longer kept in the store.
  useEffect(() => {
    if (!frontpageAnchor || !detail || typeof document === 'undefined') {
      setHighlightedAnchor(null)
      setAgedOutNotice(null)
      return
    }
    let cancelled = false
    let clearHighlight: ReturnType<typeof setTimeout> | null = null
    const attrName =
      frontpageAnchor.type === 'story'
        ? 'data-frontpage-story'
        : frontpageAnchor.type === 'item'
          ? 'data-frontpage-item'
          : 'data-frontpage-edition'
    const attrVal =
      frontpageAnchor.type === 'edition' ? String(frontpageAnchor.edition) : frontpageAnchor.id
    const escaped =
      typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
        ? CSS.escape(attrVal)
        : attrVal.replace(/["\\]/g, '\\$&')

    const findAndFocus = () => {
      const target = document.querySelector(`[${attrName}="${escaped}"]`)
      if (target) {
        const block = target.closest('[data-deck-section]') ?? target
        if (typeof block.scrollIntoView === 'function') {
          block.scrollIntoView({ behavior: 'smooth', block: 'center' })
        }
        setAgedOutNotice(null)
        setHighlightedAnchor(frontpageAnchor)
        clearHighlight = setTimeout(() => {
          if (!cancelled) setHighlightedAnchor(null)
        }, 2000)
        return true
      }
      return false
    }

    if (!findAndFocus()) {
      const subPath =
        frontpageAnchor.type === 'edition'
          ? `editions/${frontpageAnchor.edition}`
          : frontpageAnchor.type === 'story'
            ? `stories/${frontpageAnchor.id}${frontpageAnchor.edition != null ? `@${frontpageAnchor.edition}` : ''}`
            : `items/${frontpageAnchor.id}`
      const refUrl = `theuth://decks/${deckId}/${subPath}`
      const noun = frontpageAnchor.type
      const deckLabel = detail.doc.title || 'this deck'
      const client = useConnection.getState().client
      void frontpageGet(client, refUrl)
        .then((res) => {
          if (cancelled) return
          if (res.supported && res.data.status === 'not_found') {
            setAgedOutNotice(`This ${noun} is no longer kept in ${deckLabel} (90 days).`)
          } else if (!findAndFocus()) {
            setAgedOutNotice(`This ${noun} is no longer kept in ${deckLabel} (90 days).`)
          }
        })
        .catch(() => {
          if (!cancelled && !findAndFocus()) {
            setAgedOutNotice(`This ${noun} is no longer kept in ${deckLabel} (90 days).`)
          }
        })
    }

    return () => {
      cancelled = true
      if (clearHighlight) clearTimeout(clearHighlight)
    }
  }, [frontpageAnchor, deckId, detail])

  const pinned = Boolean(snapshotId)

  const interactCtx: DeckInteractContextValue = useMemo(
    () => ({
      deckId,
      scriptRev: rt?.active_rev ?? null,
      runtimeState: rt?.state ?? 'stopped',
      stale: rt?.stale ?? false,
      busy: state.actionBusy || state.controlBusy,
      pinned,
      lastResult: state.lastResult,
      invokeAction: state.invokeAction,
      controlRuntime: state.controlRuntime,
    }),
    [
      deckId,
      rt?.active_rev,
      rt?.state,
      rt?.stale,
      state.actionBusy,
      state.controlBusy,
      pinned,
      state.lastResult,
      state.invokeAction,
      state.controlRuntime,
    ],
  )

  const backendBindById = useMemo(() => {
    const map = new Map<string, SectionBindReport>()
    for (const item of detail?.bind_report ?? []) {
      map.set(item.section_id, item)
    }
    return map
  }, [detail?.bind_report])

  const frontpageConfig = useMemo(
    () => extractFrontPageConfig(state.activeData, detail?.active_script ?? null),
    [state.activeData, detail?.active_script],
  )

  const isNonHomeForAutoOpen = Boolean(rt?.mesh && !rt.mesh.is_home)
  useEffect(() => {
    if (!frontpageConfig || autoOpenedSettingsForRef.current === deckId) return
    autoOpenedSettingsForRef.current = deckId
    if (!embedded && !pinned && !isNonHomeForAutoOpen && interactive !== false && frontpageConfig.feeds.length === 0) {
      setShowFrontpageSettings(true)
    }
  }, [deckId, embedded, pinned, isNonHomeForAutoOpen, interactive, frontpageConfig])

  // Detect whether live stream frames/snapshots are newer than the initial `deck_get` detail payload
  // so stale `detail.bind_report` (e.g. pre-first-frame `missing_key`) never masks live bound sections.
  const liveDataNewerThanDetail = useMemo(() => {
    const pickLatest = (
      a?: { run_epoch: number; seq: number } | null,
      b?: { run_epoch: number; seq: number } | null,
    ) => {
      if (a && b) return compareStreamOrder(a, b) >= 0 ? a : b
      return a ?? b ?? null
    }
    const detailLatest = pickLatest(detail?.live_frame, detail?.last_snapshot)
    const stateLatest = pickLatest(state.liveFrame, state.lastSnapshot)
    if (!stateLatest) return false
    if (!detailLatest) return true
    return compareStreamOrder(stateLatest, detailLatest) > 0
  }, [detail?.live_frame, detail?.last_snapshot, state.liveFrame, state.lastSnapshot])

  if (state.isPending && !detail) {
    return <div className="p-4 text-xs text-fg-tertiary">Loading Deck…</div>
  }
  if (state.isError && !detail) {
    return (
      <div className="p-4 text-xs text-danger">
        Could not load Deck: {state.error?.message ?? 'unknown error'}
      </div>
    )
  }
  if (!detail) return null

  const allSections = detail.doc.sections
  const archivedSections = detail.doc.archived_sections ?? []
  const visibleSections = section
    ? allSections.filter((s) => s.id === section || s.alias === section)
    : allSections

  const rtState: RuntimeState = rt?.state ?? 'stopped'
  const canRun = Boolean(rt?.active_rev)
  const controls = deckControlAvailability(rtState, canRun)
  const slimChrome = hideHeader || (insideTile && !embedded)
  const isTrusted = Boolean(rt?.trusted ?? detail.trust?.trusted ?? false)
  const trustAudit = detail.trust_audit ?? []

  const canSetSchedule = Boolean(
    state.setSchedule && (state.capabilities ? state.capabilities.scheduleSet : true),
  )
  const canDeleteArchived = Boolean(
    state.sectionDelete && (state.capabilities ? state.capabilities.sectionDelete : true),
  )
  const canPurgeArchived = Boolean(
    state.archivedPurge && (state.capabilities ? state.capabilities.archivedPurge : true),
  )

  const activePendingReview =
    reviewedPending && reviewedPending.deck_id === deckId ? reviewedPending : latestPending
  const pendingSwapped = Boolean(
    activePendingReview &&
      latestPending &&
      (latestPending.rev !== activePendingReview.rev ||
        latestPending.revision_sha256 !== activePendingReview.revision_sha256 ||
        latestPending.code_sha256 !== activePendingReview.code_sha256),
  )

  const preservedSearch = {
    ...(section ? { section } : {}),
    ...(snapshotId ? { snapshot: snapshotId } : {}),
  }

  const commitTitle = () => {
    const next = editingTitle?.trim()
    setEditingTitle(null)
    if (next && next !== detail.doc.title && state.renameDeck) {
      void state.renameDeck(next)
    }
  }

  const onTitleKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') {
      e.currentTarget.blur()
    } else if (e.key === 'Escape') {
      setEditingTitle(null)
      e.currentTarget.blur()
    }
  }

  const handleApproveReviewed = async (andStart: boolean) => {
    if (embedded || !activePendingReview) return
    const digest = activePendingReview.revision_sha256?.trim()
    if (!digest) {
      notify.error('Cannot approve script without verification digest')
      return
    }
    setScriptActionBusy(true)
    try {
      await state.approveScript(activePendingReview.rev, digest, andStart)
    } finally {
      setScriptActionBusy(false)
    }
  }

  const handleRejectReviewed = async () => {
    if (embedded || !activePendingReview) return
    setScriptActionBusy(true)
    try {
      await state.rejectScript(activePendingReview.rev, 'rejected by owner')
    } finally {
      setScriptActionBusy(false)
    }
  }

  const isFrontPageDeck = isFrontPageTemplateDeck(allSections, frontpageConfig)
  const hasNoScriptOnEngine = !rt?.active_rev && !activePendingReview

  const handleReapplyFrontPageScript = async () => {
    if (embedded || reapplyBusy) return
    setReapplyBusy(true)
    try {
      if (state.reapplyTemplateScript) {
        await state.reapplyTemplateScript('front-page')
      } else {
        const res = await deckScriptReapplyTemplate(useConnection.getState().client, deckId, 'front-page')
        if (!res.supported) {
          notify.error(res.reason)
          return
        }
        state.refetch()
        notify('Front page script proposed — review and approve to start collecting')
      }
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    } finally {
      setReapplyBusy(false)
    }
  }

  const handleSetTrust = async (trusted: boolean) => {
    if (embedded || trustBusy) return
    setTrustBusy(true)
    try {
      const res = await state.setTrust(trusted)
      if (res) {
        setTrustConfirmOpen(false)
      }
    } finally {
      setTrustBusy(false)
    }
  }

  const handleResolveApproval = async (approved: boolean) => {
    if (approvalBusy) return
    setApprovalBusy(true)
    try {
      await state.resolveApproval(approved)
    } finally {
      setApprovalBusy(false)
    }
  }

  const handleAddSection = async () => {
    if (!newTitle.trim()) {
      notify.error('Section title is required')
      return
    }
    const clampedSpan = Math.max(1, Math.min(12, Math.trunc(newSpan) || 6))
    try {
      await state.sectionAdd({
        kind: newKind,
        title: newTitle.trim(),
        content: newContent,
        col_span: clampedSpan,
      })
      setNewTitle('')
      setNewContent('')
      setShowAdd(false)
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    }
  }

  const handleRestoreArchived = async (sec: DeckSection) => {
    if (restoringId) return
    setRestoringId(sec.id)
    try {
      await state.sectionArchive(sec.id, false, sec.rev)
    } catch (e) {
      notify.error(e instanceof Error ? e.message : String(e))
    } finally {
      setRestoringId(null)
    }
  }

  const handleDeleteArchived = async (sec: DeckSection) => {
    if (deletingId || !state.sectionDelete) return
    setDeletingId(sec.id)
    try {
      const ok = await state.sectionDelete(sec.id)
      if (ok) notify(`Deleted "${sec.title}" permanently`)
    } finally {
      setDeletingId(null)
    }
  }

  const handlePurgeArchived = async () => {
    if (purgingArchived || !state.archivedPurge) return
    setPurgingArchived(true)
    try {
      const ok = await state.archivedPurge()
      if (ok) {
        notify('Deleted all archived sections')
        setConfirmPurge(false)
      }
    } finally {
      setPurgingArchived(false)
    }
  }

  const isNonHome = Boolean(rt?.mesh && !rt.mesh.is_home)
  const nonHomeTitle =
    rt?.mesh && !rt.mesh.is_home
      ? `Execution is owned by home engine ${resolveDeckEngineName(rt.mesh.home_engine_id, queryClient?.getQueryData<DeckMeshRoster>(meshQueryKeys.mesh)).label}`
      : undefined

  const pillTone = SUMMARY_STATE_STYLE[runtimeSummary.state]
  const pillLabel = formatLivePillLabel(runtimeSummary)
  const updatedAgeLabel = formatRelativeAge(runtimeSummary.last_frame_at, nowMs)
  const nextRunLabel =
    runtimeSummary.state === 'live' || runtimeSummary.state === 'idle'
      ? formatCountdown(runtimeSummary.next_run_at, nowMs)
      : null

  const htmlStatus = {
    state: runtimeSummary.state,
    last_frame_at: runtimeSummary.last_frame_at ?? null,
    error: runtimeSummary.last_error?.message ?? null,
  }

  const renderLiveStatusCluster = () => (
    <div className="flex flex-wrap items-center gap-2">
      <span
        className={cn(
          'inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[11px] font-medium',
          pillTone.pill,
        )}
        data-deck-runtime-state={rtState}
        data-deck-summary-state={runtimeSummary.state}
      >
        <span className={cn('size-1.5 rounded-full', pillTone.dot)} />
        {pillLabel}
      </span>

      {!embedded && !pinned && updatedAgeLabel && (
        <span className="text-[11px] text-fg-tertiary" data-deck-updated-age>
          updated {updatedAgeLabel}
        </span>
      )}
      {!embedded && !pinned && nextRunLabel && (
        <span className="text-[11px] text-fg-tertiary" data-deck-next-run>
          · next {nextRunLabel}
        </span>
      )}

      {!embedded && isTrusted && (
        <span
          className="inline-flex items-center gap-1 rounded-full bg-fg-accent/15 px-2 py-0.5 text-[10px] font-medium text-fg-accent"
          data-deck-trusted-badge
        >
          <ShieldCheck className="size-3" /> Trusted
        </span>
      )}
      {rt?.stale && (
        <span className="inline-flex items-center gap-1 rounded-full bg-warning/15 px-2 py-0.5 text-[10px] font-medium text-warning">
          <AlertTriangle className="size-3" /> Stale
        </span>
      )}
      {snapshotId && (
        <span
          className="rounded-full bg-layer-2 px-2 py-0.5 text-[10px] font-medium text-fg-tertiary"
          data-deck-pinned-badge
        >
          Pinned snapshot
        </span>
      )}
    </div>
  )

  const renderRuntimeControls = () => (
    <div className="flex flex-wrap items-center gap-1.5">
      {!pinned && controls.start && (
        <Button
          size="sm"
          variant="default"
          data-deck-chrome-control="start"
          title={nonHomeTitle}
          disabled={state.controlBusy || isNonHome}
          onClick={() => void state.controlRuntime('start')}
        >
          <Play className="size-3.5" /> Start
        </Button>
      )}
      {!pinned && controls.pause && (
        <Button
          size="sm"
          variant="outline"
          data-deck-chrome-control="pause"
          title={nonHomeTitle}
          disabled={state.controlBusy || isNonHome}
          onClick={() => void state.controlRuntime('pause')}
        >
          <Pause className="size-3.5" /> Pause
        </Button>
      )}
      {!pinned && controls.resume && (
        <Button
          size="sm"
          variant="default"
          data-deck-chrome-control="resume"
          title={nonHomeTitle}
          disabled={state.controlBusy || isNonHome}
          onClick={() => void state.controlRuntime('resume')}
        >
          <Play className="size-3.5" /> Resume
        </Button>
      )}
      {!pinned && controls.stop && (
        <Button
          size="sm"
          variant="ghost"
          data-deck-chrome-control="stop"
          title={nonHomeTitle}
          disabled={state.controlBusy || isNonHome}
          onClick={() => void state.controlRuntime('stop')}
        >
          <Square className="size-3.5" /> Stop
        </Button>
      )}
      {!pinned && controls.runOnce && (
        <Button
          size="sm"
          variant="outline"
          data-deck-chrome-control="run_once"
          title={nonHomeTitle}
          disabled={state.controlBusy || isNonHome}
          onClick={() => void state.controlRuntime('run_once')}
        >
          <RefreshCw className="size-3.5" /> Run now
        </Button>
      )}
      {!pinned && canRun && canSetSchedule && (
        <DeckIntervalPicker
          intervalSecs={runtimeSummary.interval_secs}
          cron={runtimeSummary.cron}
          disabled={state.controlBusy || isNonHome}
          title={nonHomeTitle}
          onSelectInterval={(secs) => state.setSchedule!(secs, null)}
        />
      )}
      {pinned && (
        <Link
          to="/decks/$id"
          params={{ id: deckId }}
          search={(prev) => ({ ...keepLibraryOrigin(prev), ...(section ? { section } : {}) })}
          data-deck-view-live
          className="inline-flex items-center rounded-md border border-border-subtle px-2.5 py-1 text-xs font-medium text-fg-secondary hover:bg-layer-2 hover:text-fg-primary"
        >
          View live
        </Link>
      )}
      {isTrusted ? (
        <Button
          size="sm"
          variant="outline"
          data-deck-trust-revoke
          disabled={trustBusy}
          onClick={() => void handleSetTrust(false)}
        >
          <ShieldOff className="size-3.5" /> Revoke trust
        </Button>
      ) : (
        <Button
          size="sm"
          variant="outline"
          data-deck-trust-open
          title={nonHomeTitle}
          disabled={trustBusy || isNonHome}
          onClick={() => setTrustConfirmOpen((v) => !v)}
        >
          <ShieldCheck className="size-3.5" /> Trust this Deck
        </Button>
      )}
      {frontpageConfig && (
        <Button
          size="sm"
          variant={showFrontpageSettings ? 'secondary' : 'outline'}
          aria-pressed={showFrontpageSettings}
          data-deck-frontpage-settings-toggle
          onClick={() => setShowFrontpageSettings((v) => !v)}
          className="pointer-coarse:min-h-11"
        >
          <Settings2 className="size-3.5" /> Settings
        </Button>
      )}
      <Button
        size="sm"
        variant={inspectMode ? 'secondary' : 'ghost'}
        aria-pressed={inspectMode}
        data-deck-inspect-toggle
        title="Show section data bindings"
        onClick={() => setInspectMode((v) => !v)}
      >
        <Eye className="size-3.5" /> Inspect
      </Button>
      <Button size="sm" variant="outline" onClick={() => setShowAdd((v) => !v)}>
        <Plus className="size-3.5" /> Section
      </Button>
      <Button size="sm" variant="outline" onClick={() => setShowScript((v) => !v)} className="relative">
        <Code2 className="size-3.5" /> Script
        {latestPending && (
          <span className="ml-1 size-2 rounded-full bg-warning" aria-label="pending script review" />
        )}
      </Button>
      {!slimChrome && canPopout() && !isPopout() && !insideTile && (
        <Button
          size="sm"
          variant="ghost"
          aria-label="Open in window"
          onClick={() => {
            void openPopout({
              kind: 'deck',
              deck: deckId,
              ...(section ? { section } : {}),
              ...(snapshotId ? { snapshot: snapshotId } : {}),
              ...(detail.doc.title ? { title: detail.doc.title } : {}),
            }).catch((e) => notify.error(e instanceof Error ? e.message : String(e)))
          }}
        >
          <ExternalLink className="size-3.5" />
        </Button>
      )}
      <DeckOverflowMenu
        deckId={deckId}
        deckTitle={detail.doc.title || 'Untitled Deck'}
        canPin={hasQueryClient && !embedded}
        onRename={state.renameDeck ? () => setEditingTitle(detail.doc.title || '') : undefined}
      />
    </div>
  )

  return (
    <div
      className={cn(
        'flex min-h-0 flex-1 flex-col',
        embedded ? 'h-full overflow-y-auto p-2.5' : 'h-full overflow-hidden',
      )}
      data-deck-view={deckId}
      data-deck-embedded={embedded || undefined}
    >
      {/* Top chrome */}
      {slimChrome ? (
        <div
          className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border-subtle px-4 py-2"
          data-deck-slim-toolbar
        >
          {renderLiveStatusCluster()}
          {!embedded && renderRuntimeControls()}
        </div>
      ) : (
        <header
          data-tauri-drag-region={(!embedded && !insideTile && mac) || undefined}
          className={cn(
            'flex shrink-0 flex-wrap items-center gap-3 border-b border-border-subtle',
            embedded ? 'mb-2 pb-2' : 'px-4 py-3',
            !embedded && !insideTile && !fromLibrary && mac && sidebar && cornerPad(sidebar),
          )}
        >
          {!embedded && !insideTile && !fromLibrary && sidebar && <SidebarLead />}
          <Layers className="size-4 shrink-0 text-fg-secondary" />
          <div className="min-w-0 flex-1 space-y-0.5">
            <div className="flex flex-wrap items-center gap-2">
              {!embedded && editingTitle !== null ? (
                <input
                  autoFocus
                  aria-label="Deck title"
                  data-deck-title-input
                  value={editingTitle}
                  onChange={(e) => setEditingTitle(e.target.value)}
                  onBlur={commitTitle}
                  onKeyDown={onTitleKeyDown}
                  className="min-w-[160px] rounded-md border border-fg-accent bg-background px-2 py-0.5 text-sm font-semibold outline-none"
                />
              ) : (
                <h1
                  className={cn(
                    'truncate font-semibold',
                    embedded ? 'text-xs' : 'text-sm',
                    !embedded && state.renameDeck && 'cursor-pointer rounded px-1 -mx-1 hover:bg-layer-2',
                  )}
                  title={!embedded && state.renameDeck ? 'Click to rename' : undefined}
                  onClick={() => {
                    if (!embedded && state.renameDeck) {
                      setEditingTitle(detail.doc.title || '')
                    }
                  }}
                >
                  {detail.doc.title || 'Untitled Deck'}
                </h1>
              )}
              {renderLiveStatusCluster()}
            </div>
            {!embedded && detail.doc.description && (
              <p className="truncate text-xs text-fg-tertiary">{detail.doc.description}</p>
            )}
          </div>

          {!embedded && renderRuntimeControls()}
          {embedded && (
            <Link
              to="/decks/$id"
              params={{ id: deckId }}
              search={preservedSearch}
              className="text-[11px] text-fg-tertiary hover:text-fg-primary"
            >
              Open →
            </Link>
          )}
        </header>
      )}

      {/* Main scrollable content */}
      <div className={cn('min-h-0 flex-1 space-y-3', embedded ? '' : 'overflow-y-auto p-4')}>
        {/* 249 §9.3: aged-out deep-link notice */}
        {agedOutNotice && (
          <div
            role="status"
            data-frontpage-aged-out
            className="flex items-center justify-between gap-2 rounded-xl border border-border bg-layer-1 px-3.5 py-2.5 text-xs text-fg-secondary"
          >
            <span>{agedOutNotice}</span>
            <button
              type="button"
              aria-label="Dismiss notice"
              onClick={() => setAgedOutNotice(null)}
              className="rounded p-1 hover:bg-layer-2 hover:text-foreground pointer-coarse:min-h-10 pointer-coarse:min-w-10"
            >
              <X className="size-3.5" />
            </button>
          </div>
        )}

        {/* 249 §3.2 / P4: collapsible Front page settings panel (collapsed by default) */}
        {!embedded && frontpageConfig && showFrontpageSettings && (
          <FrontPageSettingsPanel
            deckId={deckId}
            deckTitle={detail.doc.title || 'My front page'}
            config={frontpageConfig}
            models={DEFAULT_FRONTPAGE_MODELS}
            runtimeSummary={runtimeSummary}
            activeScript={detail.active_script ?? null}
            readOnly={pinned || isNonHome || interactive === false}
            invokeAction={state.invokeAction}
            onChangeSchedule={
              canSetSchedule && state.setSchedule
                ? async (intervalSecs, cron) => {
                    await state.setSchedule?.(intervalSecs, cron)
                  }
                : undefined
            }
            onChangeDailyLimits={async (usdPerDay) => {
              await deckLimitsSet(useConnection.getState().client, {
                deck_id: deckId,
                invoke_usd_per_day: usdPerDay,
              })
            }}
            onClose={() => setShowFrontpageSettings(false)}
          />
        )}

        {/* Live stream closed / connection notice (Medium #12) */}
        {state.subscriptionClosed && (
          <div
            className="rounded-lg border border-warning/40 bg-warning/10 px-3 py-2 text-xs text-warning"
            data-deck-stream-closed={state.subscriptionClosed}
          >
            {state.subscriptionClosed === 'deck_deleted'
              ? 'This Deck was deleted; live updates have ended.'
              : 'Live connection closed. Reconnecting…'}
          </div>
        )}
        {state.subscriptionError && !state.subscriptionClosed && (
          <div
            className="rounded-lg border border-warning/40 bg-warning/10 px-3 py-2 text-xs text-warning"
            data-deck-stream-error
          >
            Live stream disconnected: {state.subscriptionError} — retrying…
          </div>
        )}

        {/* Mesh home engine & source node status */}
        {rt?.mesh && (
          <DeckMeshBar mesh={rt.mesh} hasLastSnapshot={Boolean(state.lastSnapshot)} embedded={embedded} />
        )}

        {/* Explicit owner trust confirmation panel (full-page home owner UI only; never embedded or non-home) */}
        {!embedded && !isNonHome && trustConfirmOpen && !isTrusted && (
          <div
            className="space-y-2 rounded-xl border border-fg-accent/40 bg-fg-accent/10 p-3.5 text-xs"
            data-deck-trust-confirm-panel
          >
            <div className="flex items-center justify-between gap-2 font-medium text-fg-primary">
              <span className="inline-flex items-center gap-1.5">
                <ShieldCheck className="size-4 text-fg-accent" />
                Trust this Deck (Autonomous Execution Mode)
              </span>
              <button type="button" onClick={() => setTrustConfirmOpen(false)} aria-label="Close trust confirmation">
                <X className="size-3.5" />
              </button>
            </div>
            <p className="text-fg-secondary">
              Enabling trust <strong>runs current/future Monty code and tool/MCP calls without approval prompts</strong>{' '}
              until you revoke it.
            </p>
            <ul className="list-disc space-y-0.5 pl-4 text-[11px] text-fg-secondary">
              <li>
                Future script revisions auto-approve and are recorded in the audit log with their canonical SHA-256
                hashes.
              </li>
              <li>
                Current runtime activity is preserved — enabling trust never silently starts a paused or stopped Deck.
              </li>
              <li>
                Machine-local to this engine only; trust does not replicate or transfer on mesh home moves, and source
                nodes require separate local grants.
              </li>
              <li>
                Non-bypassable safeguards remain active: <code>human_only</code>, <code>always_ask</code>, risk caps,
                isolated workdir, blocked re-entrant <code>deck_*</code> tools, and OS controls still apply. Routine
                approvals remain governed by routines.
              </li>
            </ul>
            <div className="flex flex-wrap items-center justify-end gap-1.5">
              <Button size="sm" variant="ghost" disabled={trustBusy} onClick={() => setTrustConfirmOpen(false)}>
                Cancel
              </Button>
              <Button
                size="sm"
                data-deck-trust-confirm
                disabled={trustBusy}
                onClick={() => void handleSetTrust(true)}
              >
                <ShieldCheck className="size-3.5" /> Enable Trust
              </Button>
            </div>
          </div>
        )}

        {/* No-script recovery banner (when active_rev is null and no pending script exists on this engine) */}
        {hasNoScriptOnEngine && (
          <div
            role="status"
            data-deck-no-script-banner
            className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-warning/40 bg-warning/8 p-3.5 text-xs"
          >
            <div className="min-w-0 space-y-1">
              <div className="flex items-center gap-2 font-medium text-fg-primary">
                <AlertTriangle className="size-4 shrink-0 text-warning" />
                <span>This deck has no script on this engine.</span>
              </div>
              <p className="text-fg-secondary">
                {isFrontPageDeck
                  ? 'Re-apply the front page script to review, approve, and resume collecting.'
                  : 'Open Script to inspect or propose a collector script for this engine.'}
              </p>
            </div>
            {isFrontPageDeck &&
              (embedded ? (
                <Link
                  to="/decks/$id"
                  params={{ id: deckId }}
                  search={preservedSearch}
                  data-deck-no-script-open-full
                  className="inline-flex items-center gap-1 rounded-md border border-warning/50 bg-background/80 px-2.5 py-1.5 text-xs font-medium text-fg-primary hover:bg-background pointer-coarse:min-h-11"
                >
                  Open full Deck to re-apply script →
                </Link>
              ) : (
                <Button
                  size="sm"
                  data-deck-reapply-frontpage-script
                  disabled={reapplyBusy || isNonHome}
                  title={nonHomeTitle}
                  onClick={() => void handleReapplyFrontPageScript()}
                  className="pointer-coarse:min-h-11"
                >
                  <RefreshCw className={cn('size-3.5', reapplyBusy && 'animate-spin')} />
                  {reapplyBusy ? 'Re-applying…' : 'Re-apply front page script'}
                </Button>
              ))}
          </div>
        )}

        {/* Pending script approval gate card (code & digests collapsed by default) */}
        {activePendingReview && (
          <div
            className="rounded-xl border border-warning/40 bg-warning/8 p-3.5 text-xs"
            data-deck-pending-review={activePendingReview.rev}
            data-deck-pending-digest={activePendingReview.revision_sha256}
          >
            {embedded ? (
              <div className="flex flex-wrap items-center justify-between gap-2" data-deck-embedded-approval-gate>
                <div className="flex items-center gap-2 font-medium text-fg-primary">
                  <ShieldAlert className="size-4 text-warning" />
                  <span>Revision {activePendingReview.rev} awaiting approval</span>
                </div>
                <Link
                  to="/decks/$id"
                  params={{ id: deckId }}
                  search={preservedSearch}
                  className="inline-flex items-center gap-1 rounded-md border border-warning/50 bg-background/80 px-2 py-1 text-[11px] font-medium text-fg-primary hover:bg-background"
                >
                  Open full Deck to review &amp; approve →
                </Link>
              </div>
            ) : (
              <>
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="space-y-1">
                    <div className="flex items-center gap-2 font-medium text-fg-primary">
                      <ShieldAlert className="size-4 shrink-0 text-warning" />
                      <span>Revision {activePendingReview.rev} awaiting your approval</span>
                    </div>
                    <p className="text-fg-secondary">
                      Proposed by {formatAuthorName(activePendingReview.proposed_by)} —{' '}
                      {activePendingReview.change_summary || 'Update collector script'}. Runs{' '}
                      <span className="font-medium text-fg-primary" data-deck-review-schedule>
                        {formatScriptSchedule(activePendingReview)}
                      </span>
                      .
                    </p>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Button
                      size="sm"
                      data-deck-approve="start"
                      disabled={scriptActionBusy || !activePendingReview.revision_sha256}
                      onClick={() => void handleApproveReviewed(true)}
                    >
                      <Check className="size-3.5" /> Approve &amp; start collecting
                    </Button>
                    <Button
                      size="sm"
                      variant="outline"
                      data-deck-approve="only"
                      disabled={scriptActionBusy || !activePendingReview.revision_sha256}
                      onClick={() => void handleApproveReviewed(false)}
                    >
                      Approve without starting
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      data-deck-approve="reject"
                      disabled={scriptActionBusy}
                      onClick={() => void handleRejectReviewed()}
                    >
                      Reject revision
                    </Button>
                  </div>
                </div>

                {pendingSwapped && latestPending && (
                  <div
                    className="mt-2.5 flex flex-wrap items-center justify-between gap-2 rounded-lg border border-warning bg-warning/20 px-2.5 py-1.5 text-[11px] text-fg-primary"
                    data-deck-pending-superseded
                  >
                    <span>
                      Newer <strong>Revision {latestPending.rev}</strong> arrived while you were reviewing Revision{' '}
                      {activePendingReview.rev}. Your approval buttons remain locked to Revision{' '}
                      {activePendingReview.rev}.
                    </span>
                    <Button
                      size="sm"
                      variant="outline"
                      data-deck-load-latest-pending
                      onClick={() => setReviewedPending(latestPending)}
                    >
                      Review Revision {latestPending.rev}
                    </Button>
                  </div>
                )}

                <details className="mt-2.5 rounded-lg border border-border-subtle bg-background/70" data-deck-review-details>
                  <summary className="cursor-pointer select-none px-2.5 py-1.5 text-[11px] font-medium text-fg-secondary hover:text-fg-primary">
                    View code &amp; details ({activePendingReview.declared_actions.length}{' '}
                    {activePendingReview.declared_actions.length === 1 ? 'action' : 'actions'},{' '}
                    {activePendingReview.triggers?.length ?? 0}{' '}
                    {(activePendingReview.triggers?.length ?? 0) === 1 ? 'trigger' : 'triggers'})
                  </summary>
                  <div className="space-y-2 border-t border-border-subtle p-2.5">
                    <pre
                      className="max-h-48 overflow-auto rounded-lg bg-layer-1 p-2.5 font-mono text-[11px] text-fg-primary"
                      data-deck-review-code
                    >
                      {activePendingReview.code}
                    </pre>
                    <dl className="grid grid-cols-1 gap-2 text-[11px] sm:grid-cols-2">
                      <div>
                        <dt className="text-fg-tertiary">
                          Declared actions ({activePendingReview.declared_actions.length})
                        </dt>
                        <dd className="text-fg-primary" data-deck-review-actions>
                          {activePendingReview.declared_actions.length === 0 ? (
                            <span className="text-fg-tertiary">None</span>
                          ) : (
                            <ul className="space-y-0.5">
                              {activePendingReview.declared_actions.map((a) => (
                                <li key={a.name} className="font-mono">
                                  {a.name}
                                  {a.title ? ` (${a.title})` : ''}
                                  {a.mutates_state ? ' · mutates' : ' · read-only'}
                                  {a.allow_while_paused ? ' · paused-ok' : ''}
                                </li>
                              ))}
                            </ul>
                          )}
                        </dd>
                      </div>
                      <div>
                        <dt className="text-fg-tertiary">
                          Routine triggers ({activePendingReview.triggers?.length ?? 0})
                        </dt>
                        <dd className="text-fg-primary" data-deck-review-triggers>
                          {!activePendingReview.triggers || activePendingReview.triggers.length === 0 ? (
                            <span className="text-fg-tertiary">None</span>
                          ) : (
                            <ul className="space-y-0.5">
                              {activePendingReview.triggers.map((t) => (
                                <li key={t.id} className="font-mono" data-deck-review-trigger={t.id}>
                                  <strong>{t.id}</strong>: {formatTriggerCondition(t)} → routine:{' '}
                                  <span className="text-fg-accent">{t.routine}</span>
                                </li>
                              ))}
                            </ul>
                          )}
                        </dd>
                      </div>
                      <div>
                        <dt className="text-fg-tertiary">Revision verification digest</dt>
                        <dd className="break-all font-mono text-[10px] text-fg-secondary" data-deck-review-revision-sha256>
                          {activePendingReview.revision_sha256}
                        </dd>
                      </div>
                      <div>
                        <dt className="text-fg-tertiary">Code verification digest</dt>
                        <dd className="break-all font-mono text-[10px] text-fg-secondary" data-deck-review-code-sha256>
                          {activePendingReview.code_sha256}
                        </dd>
                      </div>
                    </dl>
                  </div>
                </details>
              </>
            )}
          </div>
        )}

        {/* Live tool approval pause banner */}
        {state.pendingApproval && (
          <div
            className="rounded-xl border border-warning/50 bg-warning/15 p-3 text-xs"
            data-deck-tool-approval={state.pendingApproval.approval_id}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="font-medium text-fg-primary">
                Runtime paused for tool approval: <code className="font-mono">{state.pendingApproval.tool}</code> (
                {state.pendingApproval.risk})
              </div>
              <div className="flex items-center gap-1.5">
                <Button
                  size="sm"
                  data-deck-tool-approve="allow"
                  disabled={approvalBusy}
                  onClick={() => void handleResolveApproval(true)}
                >
                  Allow
                </Button>
                <Button
                  size="sm"
                  variant="destructive"
                  data-deck-tool-approve="deny"
                  disabled={approvalBusy}
                  onClick={() => void handleResolveApproval(false)}
                >
                  Deny
                </Button>
              </div>
            </div>
            <pre className="mt-1.5 max-h-24 overflow-auto rounded bg-background/80 p-1.5 font-mono text-[11px]">
              {JSON.stringify(state.pendingApproval.args, null, 2)}
            </pre>
          </div>
        )}

        {/* Readable script error banner with line number & Run now retry */}
        {runtimeSummary.last_error && (
          <div
            role="alert"
            data-deck-error-banner
            className="flex flex-wrap items-start justify-between gap-3 rounded-xl border border-danger/30 bg-danger/10 px-3.5 py-2.5 text-xs text-danger"
          >
            <div className="min-w-0 flex-1 space-y-0.5">
              <div className="flex flex-wrap items-center gap-2 font-medium">
                <AlertTriangle className="size-3.5 shrink-0" />
                <span>
                  Script error{runtimeSummary.last_error.line ? ` on line ${runtimeSummary.last_error.line}` : ''}
                </span>
                {runtimeSummary.last_error.at && (
                  <span className="font-normal text-danger/75">
                    · {formatRelativeAge(runtimeSummary.last_error.at, nowMs)}
                  </span>
                )}
              </div>
              <p className="break-words font-mono text-[11px] text-danger/90">
                {runtimeSummary.last_error.message}
              </p>
              {state.lastSnapshot && (
                <p className="text-[11px] text-danger/80">Showing last good data while paused on error.</p>
              )}
            </div>
            {!embedded && !pinned && canRun && (
              <Button
                size="sm"
                variant="outline"
                data-deck-error-retry
                disabled={state.controlBusy || isNonHome}
                onClick={() => void state.controlRuntime('run_once')}
                className="shrink-0 border-danger/30 bg-background/80 text-danger hover:bg-background"
              >
                <RefreshCw className="size-3.5" /> Run now
              </Button>
            )}
          </div>
        )}

        {/* Add Section panel */}
        {!embedded && showAdd && (
          <div className="space-y-2 rounded-xl border border-border-subtle bg-layer-1 p-3.5 text-xs">
            <div className="flex items-center justify-between font-medium">
              <span>Add section</span>
              <button type="button" onClick={() => setShowAdd(false)} aria-label="Close">
                <X className="size-3.5" />
              </button>
            </div>
            <div className="grid grid-cols-3 gap-2">
              <select
                aria-label="Section kind"
                value={newKind}
                onChange={(e) => setNewKind(e.target.value as SectionKind)}
                className="rounded-md border border-border-subtle bg-background px-2 py-1"
              >
                <option value="note">Note (Markdown)</option>
                <option value="json_render">Visual (json-render)</option>
                <option value="openui">App (OpenUI)</option>
                <option value="html">Sandboxed HTML</option>
              </select>
              <input
                aria-label="New section title"
                placeholder="Section title"
                value={newTitle}
                onChange={(e) => setNewTitle(e.target.value)}
                className="rounded-md border border-border-subtle bg-background px-2 py-1"
              />
              <input
                type="number"
                min={1}
                max={12}
                aria-label="Column span"
                value={newSpan}
                onChange={(e) => {
                  const parsed = Math.trunc(Number(e.target.value))
                  setNewSpan(Number.isFinite(parsed) ? Math.max(1, Math.min(12, parsed)) : 6)
                }}
                className="rounded-md border border-border-subtle bg-background px-2 py-1"
              />
            </div>
            <textarea
              rows={5}
              placeholder={
                newKind === 'openui'
                  ? '$deck_data = {}\nroot = Card([TextContent($deck_data.status)])'
                  : newKind === 'json_render'
                    ? '{"root":"r","elements":{"r":{"type":"Text","bind":"status","props":{"text":"Waiting…"}}}}'
                    : newKind === 'html'
                      ? '<div id="out">Waiting…</div><script>window.theuthDeck.onData(d => out.textContent = JSON.stringify(d))</script>'
                      : 'Collaborative Markdown notes (supports {{path|default}}, ```json-render, and ```mermaid)…'
              }
              value={newContent}
              onChange={(e) => setNewContent(e.target.value)}
              className="w-full rounded-md border border-border-subtle bg-background p-2 font-mono text-xs"
            />
            <div className="flex justify-end gap-1.5">
              <Button size="sm" variant="ghost" onClick={() => setShowAdd(false)}>
                Cancel
              </Button>
              <Button size="sm" onClick={() => void handleAddSection()}>
                Add section
              </Button>
            </div>
          </div>
        )}

        {/* Script & Runtime Inspector panel (UUID-free summary) */}
        {!embedded && showScript && (
          <div className="space-y-2.5 rounded-xl border border-border-subtle bg-layer-1 p-3.5 text-xs">
            <div className="flex items-center justify-between font-medium">
              <span>Collector Script &amp; Runtime</span>
              <button type="button" onClick={() => setShowScript(false)} aria-label="Close">
                <X className="size-3.5" />
              </button>
            </div>
            <div className="grid grid-cols-2 gap-2 text-[11px] text-fg-secondary sm:grid-cols-4">
              <div>
                Active:{' '}
                <strong className="font-medium text-fg-primary">
                  {rt?.active_rev ? `Revision ${rt.active_rev}` : 'None'}
                </strong>
              </div>
              <div>
                Cadence:{' '}
                <strong className="font-medium text-fg-primary">
                  {formatInterval(runtimeSummary.interval_secs, runtimeSummary.cron) ?? 'Manual'}
                </strong>
              </div>
              <div>
                Runs: <strong className="font-medium text-fg-primary">{rt?.step_count ?? 0}</strong>
              </div>
              <div>
                Approval mode:{' '}
                <code className="font-mono text-fg-primary" data-deck-inspector-trust-mode>
                  {isTrusted ? 'trusted' : 'reviewed'}
                </code>
              </div>
            </div>
            <div className="rounded-lg border border-border-subtle bg-background/60 p-2.5 text-[11px] text-fg-secondary">
              <div className="font-medium text-fg-primary">
                Machine-local Trust:{' '}
                {isTrusted ? 'Trusted (auto-approves future revisions & eligible tool calls)' : 'Reviewed (default)'}
              </div>
              {detail.trust?.granted_at && (
                <div className="mt-0.5 text-fg-tertiary">
                  Granted by {formatAuthorName(detail.trust.granted_by)} ·{' '}
                  {formatRelativeAge(detail.trust.granted_at, nowMs) ?? detail.trust.granted_at}
                </div>
              )}
              {!isTrusted && detail.trust?.revoked_at && (
                <div className="mt-0.5 text-fg-tertiary">
                  Last revoked by {formatAuthorName(detail.trust.revoked_by)} ·{' '}
                  {formatRelativeAge(detail.trust.revoked_at, nowMs) ?? detail.trust.revoked_at}
                </div>
              )}
              {trustAudit.length > 0 && (
                <div className="mt-2" data-deck-trust-audit>
                  <div className="mb-1 font-medium text-fg-secondary">Trust Audit Trail ({trustAudit.length})</div>
                  <ul className="max-h-32 space-y-0.5 overflow-y-auto font-mono text-[10px] text-fg-tertiary">
                    {trustAudit.map((ev) => (
                      <li key={ev.id} className="flex flex-wrap items-baseline justify-between gap-2">
                        <span>
                          <strong className="text-fg-primary">{ev.event}</strong> · {formatAuthorName(ev.actor)}
                          {ev.rev != null ? ` · Revision ${ev.rev}` : ''}
                          {ev.revision_sha256 ? ` · ${ev.revision_sha256.slice(0, 12)}` : ''}
                          {ev.note ? ` · ${ev.note}` : ''}
                        </span>
                        <span>{formatRelativeAge(ev.created_at, nowMs) ?? ev.created_at}</span>
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
            {detail.active_script ? (
              <div>
                <div className="mb-1 text-[11px] font-medium text-fg-secondary">
                  Approved Revision {detail.active_script.rev}
                  {detail.active_script.auto_approved ? ' · auto-approved (trusted)' : ''} ·{' '}
                  {detail.active_script.declared_actions.length} declared actions ·{' '}
                  {detail.active_script.triggers?.length ?? 0} triggers ·{' '}
                  {formatScriptSchedule(detail.active_script)}
                </div>
                {detail.active_script.triggers && detail.active_script.triggers.length > 0 && (
                  <ul
                    className="mb-2 space-y-0.5 rounded-lg bg-background/70 p-2 font-mono text-[11px]"
                    data-deck-active-triggers
                  >
                    {detail.active_script.triggers.map((t) => (
                      <li key={t.id}>
                        <strong>{t.id}</strong>: {formatTriggerCondition(t)} → routine: {t.routine}
                      </li>
                    ))}
                  </ul>
                )}
                <pre className="max-h-56 overflow-auto rounded-lg bg-background p-2.5 font-mono text-[11px]">
                  {detail.active_script.code}
                </pre>
              </div>
            ) : (
              <p className="text-fg-tertiary">No approved script yet.</p>
            )}
          </div>
        )}

        {/* Collaborative Sections Grid */}
        {visibleSections.length === 0 ? (
          <div
            className="rounded-xl border border-dashed border-border-subtle p-6 text-center text-xs text-fg-tertiary"
            data-deck-empty-sections
          >
            {section ? (
              <div className="space-y-2">
                <p>Section &ldquo;{section}&rdquo; not found.</p>
                {!embedded && (
                  <Link
                    to="/decks/$id"
                    params={{ id: deckId }}
                    search={(prev) => ({ ...keepLibraryOrigin(prev), ...(snapshotId ? { snapshot: snapshotId } : {}) })}
                    className="inline-block text-fg-secondary underline hover:text-fg-primary"
                  >
                    Show all sections
                  </Link>
                )}
              </div>
            ) : (
              'No sections yet. Add a Visual, OpenUI app, Markdown note, or sandboxed HTML section.'
            )}
          </div>
        ) : (
          <div className={cn(embedded ? 'space-y-2.5' : 'grid grid-cols-12 gap-3')}>
            {visibleSections.map((sec, i) => {
              const sectionData = selectSectionDeckData(sec, {
                isPinned: pinned,
                pinnedSnapshot: pinned ? state.lastSnapshot : null,
                globalFrame: state.globalFrame,
                globalSnapshot: state.globalSnapshot,
                sectionFrames: state.sectionFrames,
                sectionSnapshots: state.sectionSnapshots,
                fallbackData: state.activeData,
              })
              const backendBind = liveDataNewerThanDetail ? undefined : backendBindById.get(sec.id)
              const liveBind = computeSectionBindReport(sec, sectionData, runtimeSummary.last_frame_at)
              const bindReport =
                backendBind && !(backendBind.status === 'missing_key' && liveBind.status === 'bound')
                  ? backendBind
                  : liveBind
              const effectiveInteractive = (interactive ?? !embedded) && !pinned
              return (
                <SectionItem
                  key={sec.id}
                  deckId={deckId}
                  deckTitle={detail.doc.title || 'My front page'}
                  section={sec}
                  index={i}
                  total={visibleSections.length}
                  focused={detail.doc.focus?.section === sec.id || hashMatchedSectionId === sec.id}
                  embedded={embedded}
                  pinned={pinned}
                  interactive={effectiveInteractive}
                  inspectMode={inspectMode}
                  sectionData={sectionData}
                  bindReport={bindReport}
                  lastFrameAt={runtimeSummary.last_frame_at ?? null}
                  htmlStatus={htmlStatus}
                  activeScript={detail.active_script ?? null}
                  interactCtx={interactCtx}
                  highlightedAnchor={highlightedAnchor}
                  state={state}
                />
              )
            })}
          </div>
        )}

        {/* Collapsible Archived (n) section group with Restore, Delete permanently, and Delete all archived */}
        {!embedded && archivedSections.length > 0 && (
          <div className="rounded-xl border border-border-subtle bg-layer-1/40 p-3 text-xs" data-deck-archived-panel>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <button
                type="button"
                className="flex items-center gap-1.5 font-medium text-fg-secondary hover:text-fg-primary"
                aria-expanded={showArchived}
                data-deck-archived-toggle
                onClick={() => {
                  setShowArchived((v) => !v)
                  setConfirmPurge(false)
                }}
              >
                {showArchived ? <ChevronDown className="size-3.5" /> : <ChevronRight className="size-3.5" />}
                <span>Archived ({archivedSections.length})</span>
              </button>

              {showArchived && canPurgeArchived && (
                <div className="flex items-center gap-1.5">
                  {confirmPurge ? (
                    <>
                      <span className="text-[11px] text-danger">Delete all {archivedSections.length}?</span>
                      <Button
                        size="sm"
                        variant="destructive"
                        data-deck-archived-purge-confirm
                        disabled={purgingArchived}
                        onClick={() => void handlePurgeArchived()}
                      >
                        Confirm delete all
                      </Button>
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={purgingArchived}
                        onClick={() => setConfirmPurge(false)}
                      >
                        Cancel
                      </Button>
                    </>
                  ) : (
                    <Button
                      size="sm"
                      variant="ghost"
                      data-deck-archived-purge
                      disabled={purgingArchived}
                      onClick={() => setConfirmPurge(true)}
                      className="text-danger hover:bg-danger/10 hover:text-danger"
                    >
                      <Trash2 className="size-3.5" /> Delete all archived
                    </Button>
                  )}
                </div>
              )}
            </div>

            {showArchived && (
              <ul className="mt-2.5 space-y-1.5">
                {archivedSections.map((sec) => (
                  <li
                    key={sec.id}
                    className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border-subtle bg-background/70 px-3 py-2"
                    data-deck-archived-section={sec.id}
                  >
                    <div className="min-w-0 flex-1">
                      <span className="font-medium text-fg-primary">{sec.title || 'Untitled section'}</span>
                      <span className="ml-2 text-[11px] text-fg-tertiary">
                        {formatSectionKind(sec.kind)}
                        {formatRelativeAge(sec.updated_at, nowMs)
                          ? ` · ${formatRelativeAge(sec.updated_at, nowMs)}`
                          : ''}
                      </span>
                    </div>
                    <div className="flex items-center gap-1.5">
                      <Button
                        size="sm"
                        variant="outline"
                        data-deck-archived-restore={sec.id}
                        disabled={restoringId === sec.id || deletingId === sec.id}
                        onClick={() => void handleRestoreArchived(sec)}
                      >
                        <ArchiveRestore className="size-3.5" /> Restore
                      </Button>
                      {canDeleteArchived && (
                        <Button
                          size="sm"
                          variant="ghost"
                          data-deck-archived-delete={sec.id}
                          disabled={deletingId === sec.id || restoringId === sec.id}
                          onClick={() => void handleDeleteArchived(sec)}
                          className="text-danger hover:bg-danger/10 hover:text-danger"
                        >
                          <Trash2 className="size-3.5" /> Delete permanently
                        </Button>
                      )}
                    </div>
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    </div>
  )
}

function DeckOverflowMenu({
  deckId,
  deckTitle,
  canPin,
  onRename,
}: {
  deckId: string
  deckTitle: string
  canPin: boolean
  onRename?: () => void
}) {
  if (canPin) {
    return <DeckOverflowMenuWithPin deckId={deckId} deckTitle={deckTitle} onRename={onRename} />
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button size="sm" variant="ghost" aria-label="Deck actions" data-deck-overflow-trigger>
          <MoreHorizontal className="size-3.5" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {onRename && (
          <DropdownMenuItem onSelect={onRename}>
            <Pencil /> Rename Deck
          </DropdownMenuItem>
        )}
        <DropdownMenuItem onSelect={() => void copyIdToClipboard('Deck link', deckDeepLink(deckId))}>
          <Link2 /> Copy link
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => void copyIdToClipboard('Deck ID', deckId)}>
          <Copy /> Copy ID
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

function DeckOverflowMenuWithPin({
  deckId,
  deckTitle,
  onRename,
}: {
  deckId: string
  deckTitle: string
  onRename?: () => void
}) {
  const [pinDialogOpen, setPinDialogOpen] = useState(false)
  const decksList = useDecksList(50, true)
  const setDeckPin = useSetDeckPin()
  const currentPin = useMemo(
    () => decksList.data?.find((d) => d.id === deckId)?.pin ?? null,
    [decksList.data, deckId],
  )

  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button size="sm" variant="ghost" aria-label="Deck actions" data-deck-overflow-trigger>
            <MoreHorizontal className="size-3.5" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end">
          {!currentPin ? (
            <DropdownMenuItem onSelect={() => setPinDialogOpen(true)} data-deck-overflow-pin="pin">
              <Pin /> Pin to sidebar
            </DropdownMenuItem>
          ) : (
            <>
              <DropdownMenuItem onSelect={() => setPinDialogOpen(true)} data-deck-overflow-pin="edit">
                <Palette /> Change pin icon…
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={() => {
                  setDeckPin.mutate(
                    { deck_id: deckId, pinned: false },
                    { onSuccess: () => notify('Unpinned from sidebar') },
                  )
                }}
                data-deck-overflow-pin="unpin"
              >
                <PinOff /> Unpin from sidebar
              </DropdownMenuItem>
            </>
          )}
          <DropdownMenuSeparator />
          {onRename && (
            <DropdownMenuItem onSelect={onRename}>
              <Pencil /> Rename Deck
            </DropdownMenuItem>
          )}
          <DropdownMenuItem onSelect={() => void copyIdToClipboard('Deck link', deckDeepLink(deckId))}>
            <Link2 /> Copy link
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={() => void copyIdToClipboard('Deck ID', deckId)}>
            <Copy /> Copy ID
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>

      <DeckPinDialog
        open={pinDialogOpen}
        onOpenChange={setPinDialogOpen}
        deckTitle={deckTitle}
        pin={currentPin}
        busy={setDeckPin.isPending}
        onSave={(values) => {
          setDeckPin.mutate(
            {
              deck_id: deckId,
              pinned: true,
              icon: values.icon,
              color: values.color ?? '',
              label: values.label ?? '',
            },
            {
              onSuccess: () => {
                setPinDialogOpen(false)
                notify(currentPin ? 'Updated pinned deck' : 'Pinned to sidebar')
              },
            },
          )
        }}
        onUnpin={() => {
          setDeckPin.mutate(
            { deck_id: deckId, pinned: false },
            {
              onSuccess: () => {
                setPinDialogOpen(false)
                notify('Unpinned from sidebar')
              },
            },
          )
        }}
      />
    </>
  )
}
