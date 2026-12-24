import { useMutation, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import {
  AlertTriangle,
  ChevronDown,
  Copy,
  Globe,
  Layers,
  LayoutTemplate,
  MoreHorizontal,
  Newspaper,
  Pencil,
  Plus,
  ShieldCheck,
  Sparkles,
  Trash2,
} from 'lucide-react'
import { type KeyboardEvent, useMemo, useState } from 'react'
import { useViewDrag } from '@/components/chat/Panes'
import { SectionBand } from '@/components/nav/SectionBand'
import { SectionRow } from '@/components/nav/SectionRow'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Skeleton } from '@/components/ui/skeleton'
import { inLens, useActiveLens } from '@/lib/lens'
import { notify } from '@/lib/notify'
import { cn } from '@/lib/utils'
import { useConnection } from '@/store/connection'
import {
  formatLivePillLabel,
  formatRelativeAge,
  mapRuntimeStateToSummary,
} from './deck-format'
import { deckPinColorClass, deckPinIcon } from './DeckPinIcons'
import type { DeckSummary, RuntimeSummaryState } from './types'
import { decksKey, useCreateDeck, useDecksList } from './useDeckLive'

export const DECKS_BLURB =
  'Decks are live dashboards that combine collaborative visuals with review-gated scripts to keep your metrics up to date.'

const PILL_TONE: Record<RuntimeSummaryState, { pill: string; dot: string }> = {
  live: { pill: 'bg-success/15 text-success', dot: 'bg-success animate-pulse' },
  paused: { pill: 'bg-warning/15 text-warning', dot: 'bg-warning' },
  stopped: { pill: 'bg-layer-2 text-fg-tertiary', dot: 'bg-fg-tertiary/60' },
  error: { pill: 'bg-danger/15 text-danger', dot: 'bg-danger' },
  pending_review: { pill: 'bg-warning/20 text-warning', dot: 'bg-warning' },
  idle: { pill: 'bg-info/15 text-info', dot: 'bg-info' },
}

function MiniSparkline({ values, live }: { values?: number[] | null; live: boolean }) {
  if (!values || values.length < 2) {
    // Cheap geometric thumbnail hinting at a dashboard layout without fake data.
    return (
      <div
        aria-hidden
        className="flex h-7 w-14 shrink-0 items-end gap-0.5 rounded-md border border-border-subtle bg-background/60 p-1"
      >
        <span className={cn('h-2.5 flex-1 rounded-[2px]', live ? 'bg-success/35' : 'bg-layer-2')} />
        <span className={cn('h-4 flex-1 rounded-[2px]', live ? 'bg-success/55' : 'bg-layer-2')} />
        <span className={cn('h-3 flex-1 rounded-[2px]', live ? 'bg-success/40' : 'bg-layer-2')} />
        <span className={cn('h-5 flex-1 rounded-[2px]', live ? 'bg-success/65' : 'bg-layer-2')} />
      </div>
    )
  }
  const finite = values.filter((v) => typeof v === 'number' && Number.isFinite(v))
  if (finite.length < 2) return null
  const min = Math.min(...finite)
  const max = Math.max(...finite)
  const span = max - min || 1
  const w = 56
  const h = 24
  const pad = 2
  const points = finite
    .map((v, i) => {
      const x = pad + (i / (finite.length - 1)) * (w - pad * 2)
      const y = h - pad - ((v - min) / span) * (h - pad * 2)
      return `${x.toFixed(1)},${y.toFixed(1)}`
    })
    .join(' ')
  return (
    <svg
      aria-hidden
      viewBox={`0 0 ${w} ${h}`}
      className="h-7 w-14 shrink-0 rounded-md border border-border-subtle bg-background/60 p-0.5"
      data-deck-card-sparkline
    >
      <polyline
        fill="none"
        stroke="var(--chart-1, currentColor)"
        strokeWidth="1.5"
        strokeLinecap="round"
        strokeLinejoin="round"
        points={points}
      />
    </svg>
  )
}

function DeckCard({ d }: { d: DeckSummary }) {
  const api = useConnection((s) => s.api)
  const qc = useQueryClient()
  const [renaming, setRenaming] = useState<string | null>(null)
  const title = d.title || 'Untitled Deck'
  const drag = useViewDrag(`/decks/${encodeURIComponent(d.id)}`, title)
  const PinIcon = d.pin ? deckPinIcon(d.pin.icon) : null
  const pinColor = deckPinColorClass(d.pin?.color)

  const summaryState = mapRuntimeStateToSummary(
    d.state,
    Boolean(d.pending_rev && !d.active_rev),
  )
  const pillTone = PILL_TONE[summaryState]
  const pillLabel = formatLivePillLabel({
    state: summaryState,
    interval_secs: d.interval_secs ?? null,
    cron: d.cron ?? null,
  })
  const updatedLabel = formatRelativeAge(d.last_frame_at ?? d.updated_ms)

  const rename = useMutation({
    mutationFn: async (t: string) => {
      if (!api) throw new Error('Not connected')
      await api.doc_rename(d.id, t)
    },
    onSuccess: () => void qc.invalidateQueries({ queryKey: decksKey }),
    onError: (e) => notify.error(e instanceof Error ? e.message : String(e)),
  })

  const del = useMutation({
    mutationFn: async () => {
      if (!api) throw new Error('Not connected')
      await api.doc_delete(d.id)
    },
    onSuccess: () => {
      void qc.invalidateQueries({ queryKey: decksKey })
      notify(`Deleted ${title}`)
    },
    onError: (e) => notify.error(e instanceof Error ? e.message : String(e)),
  })

  const commit = () => {
    const t = renaming?.trim()
    setRenaming(null)
    if (t && t !== d.title) rename.mutate(t)
  }

  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') e.currentTarget.blur()
    else if (e.key === 'Escape') {
      setRenaming(null)
      e.currentTarget.blur()
    }
  }

  const copyId = async () => {
    try {
      await navigator.clipboard.writeText(d.id)
      notify('Copied Deck ID')
    } catch {
      notify.error('Could not copy Deck ID')
    }
  }

  return (
    <li className="group relative flex flex-col rounded-xl border border-border-subtle bg-layer-1/60 transition-colors hover:border-border hover:bg-layer-1">
      {renaming !== null ? (
        <div className="p-3.5">
          <input
            autoFocus
            aria-label="Deck title"
            className="w-full rounded-md border border-fg-accent bg-background px-2 py-1 text-sm font-medium outline-none"
            value={renaming}
            onChange={(e) => setRenaming(e.target.value)}
            onBlur={commit}
            onKeyDown={onKeyDown}
          />
        </div>
      ) : (
        <Link
          to="/decks/$id"
          params={{ id: d.id }}
          {...drag}
          className="flex flex-1 flex-col gap-2.5 p-3.5 pr-10 text-left"
          data-deck-row={d.id}
        >
          <div className="flex items-start justify-between gap-2.5">
            <div className="min-w-0 flex-1 space-y-1">
              <div className="flex flex-wrap items-center gap-1.5">
                {PinIcon && (
                  <PinIcon
                    className={cn('size-3.5 shrink-0', pinColor ?? 'text-fg-secondary')}
                    aria-label="Pinned to sidebar"
                    data-deck-card-pinned={d.id}
                  />
                )}
                <span className="truncate text-sm font-semibold text-fg-primary">{title}</span>
                {d.trusted && (
                  <span
                    className="inline-flex items-center gap-0.5 rounded-full bg-fg-accent/15 px-1.5 py-0.5 text-[10px] font-medium text-fg-accent"
                    data-deck-row-trusted
                  >
                    <ShieldCheck className="size-3" /> Trusted
                  </span>
                )}
              </div>
              {d.description ? (
                <p className="line-clamp-2 text-xs text-fg-tertiary">{d.description}</p>
              ) : (
                <p className="text-xs text-fg-tertiary/70">No description</p>
              )}
            </div>
            <MiniSparkline values={d.spark} live={summaryState === 'live'} />
          </div>

          <div className="mt-auto flex flex-wrap items-center gap-2 pt-1 text-[11px] text-fg-tertiary">
            <span
              className={cn(
                'inline-flex items-center gap-1.5 rounded-full px-2 py-0.5 text-[10px] font-medium',
                pillTone.pill,
              )}
              data-deck-card-state={summaryState}
            >
              <span className={cn('size-1.5 rounded-full', pillTone.dot)} />
              {pillLabel}
            </span>
            {d.stale && (
              <span className="inline-flex items-center gap-0.5 text-[10px] font-medium text-warning">
                <AlertTriangle className="size-3" /> Stale
              </span>
            )}
            <span className="ml-auto shrink-0">
              {d.section_count} {d.section_count === 1 ? 'section' : 'sections'}
              {updatedLabel ? ` · ${updatedLabel}` : ''}
            </span>
          </div>
        </Link>
      )}

      {renaming === null && (
        <div className="absolute top-2.5 right-2">
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={`Actions for ${title}`}
                className="opacity-0 group-hover:opacity-100 focus:opacity-100 data-[state=open]:opacity-100"
              >
                <MoreHorizontal />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              {api && (
                <DropdownMenuItem onSelect={() => setRenaming(d.title)}>
                  <Pencil /> Rename
                </DropdownMenuItem>
              )}
              <DropdownMenuItem onSelect={() => void copyId()}>
                <Copy /> Copy ID
              </DropdownMenuItem>
              {api && (
                <>
                  <DropdownMenuSeparator />
                  <DropdownMenuItem
                    variant="destructive"
                    disabled={del.isPending}
                    onSelect={() => del.mutate()}
                  >
                    <Trash2 /> Delete
                  </DropdownMenuItem>
                </>
              )}
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      )}
    </li>
  )
}

export function DecksList() {
  const navigate = useNavigate()
  const activeLens = useActiveLens()
  const list = useDecksList()
  const visible = useMemo(
    () => (list.data ? list.data.filter((d) => inLens(activeLens, d.project ?? null)) : undefined),
    [list.data, activeLens],
  )
  const create = useCreateDeck()

  const createAndOpen = (opts: { example?: boolean; template?: string }) => {
    create.mutate(
      opts.template
        ? { template: opts.template }
        : opts.example
          ? { example: true }
          : { title: 'Untitled Deck' },
      {
        onSuccess: (detail) => {
          void navigate({ to: '/decks/$id', params: { id: detail.doc.doc_id } })
        },
      },
    )
  }

  return (
    <article className="flex min-h-0 min-w-0 flex-1 flex-col">
      <SectionBand group="library" />
      <SectionRow>
        <h1 className="text-sm font-semibold">Decks</h1>
        <div className="ml-auto flex items-center gap-1.5">
          <Button
            variant="outline"
            size="sm"
            disabled={create.isPending}
            onClick={() => createAndOpen({ example: true })}
          >
            <Sparkles className="size-3.5" /> Workspace Pulse (Example)
          </Button>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="outline" size="sm" disabled={create.isPending} data-decks-from-template>
                <LayoutTemplate className="size-3.5" /> From template <ChevronDown className="size-3" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="w-60">
              <DropdownMenuItem
                data-deck-template="front-page"
                onSelect={() => createAndOpen({ template: 'front-page' })}
              >
                <Newspaper className="size-4 shrink-0" />
                <div className="min-w-0">
                  <div className="truncate text-xs font-medium">Front page</div>
                  <div className="truncate text-[11px] text-fg-tertiary">
                    Personal front page from your RSS feeds
                  </div>
                </div>
              </DropdownMenuItem>
              <DropdownMenuItem
                data-deck-template="network"
                onSelect={() => createAndOpen({ template: 'network' })}
              >
                <Globe className="size-4 shrink-0" />
                <div className="min-w-0">
                  <div className="truncate text-xs font-medium">Network monitor</div>
                  <div className="truncate text-[11px] text-fg-tertiary">
                    Live traffic, world map, DNS &amp; mesh engines
                  </div>
                </div>
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
          <Button
            variant="default"
            size="sm"
            disabled={create.isPending}
            onClick={() => createAndOpen({})}
          >
            <Plus className="size-3.5" /> New deck
          </Button>
        </div>
      </SectionRow>
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto w-full max-w-[920px] p-4">
          {list.isPending && (
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <Skeleton className="h-28 rounded-xl" />
              <Skeleton className="h-28 rounded-xl" />
            </div>
          )}
          {list.isError && <p className="p-2 text-sm text-danger">{list.error.message}</p>}
          {visible?.length === 0 && (
            <div
              className="mx-auto my-10 max-w-md space-y-4 rounded-2xl border border-dashed border-border-subtle bg-layer-1/40 p-8 text-center"
              data-decks-empty-state
            >
              <div className="mx-auto flex size-10 items-center justify-center rounded-xl bg-layer-2 text-fg-secondary">
                <Layers className="size-5" />
              </div>
              <div className="space-y-1">
                <h2 className="text-sm font-semibold text-fg-primary">No Decks yet</h2>
                <p className="text-xs leading-relaxed text-fg-tertiary">{DECKS_BLURB}</p>
              </div>
              <div className="flex flex-wrap justify-center gap-2">
                <Button size="sm" onClick={() => createAndOpen({ example: true })} disabled={create.isPending}>
                  <Sparkles className="size-3.5" /> Create Workspace Pulse (Example)
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  data-deck-template="front-page"
                  onClick={() => createAndOpen({ template: 'front-page' })}
                  disabled={create.isPending}
                >
                  <Newspaper className="size-3.5" /> Front page (Template)
                </Button>
                <Button size="sm" variant="outline" onClick={() => createAndOpen({})} disabled={create.isPending}>
                  <Plus className="size-3.5" /> New blank deck
                </Button>
              </div>
            </div>
          )}
          {visible && visible.length > 0 && (
            <ul className="grid grid-cols-1 gap-3 sm:grid-cols-2" data-decks-grid>
              {visible.map((d) => (
                <DeckCard key={d.id} d={d} />
              ))}
            </ul>
          )}
        </div>
      </div>
    </article>
  )
}
