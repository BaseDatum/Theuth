import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import {
  AlertCircle,
  Clock,
  ExternalLink,
  Layers,
  Moon,
  RefreshCw,
  Smartphone,
  Sun,
  Trash2,
} from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { Empty, Section } from '@/components/settings/shared'
import { ago } from '@/components/sidebar/AgentTree'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import { notify as toast } from '@/lib/notify'
import { openLink } from '@/lib/open-link'
import { useConnection } from '@/store/connection'
import { on } from '@/store/sessions'
import { WidgetFrame } from './WidgetRenderer'
import {
  type ButtonIntent,
  WIDGET_FAMILY_LABEL,
  WIDGET_FAMILY_SIZE,
  type WidgetFamily,
  type WidgetSnapshot,
  type WidgetSummary,
  isDeckDataSource,
  isStaticDataSource,
  toNumberMs,
} from './types'

export const WIDGETS_QUERY_KEY = ['widgets', 'list'] as const
const WIDGETS_CHANGED_TOPIC = 'widgets.changed@1'

type RawOn = (topic: string, type: string, handler: (ev: unknown) => void) => () => void

function detectAppearance(): 'dark' | 'light' {
  if (typeof document !== 'undefined' && document.documentElement.classList.contains('light')) {
    return 'light'
  }
  return 'dark'
}

function previewScaleForFamily(family: WidgetFamily): number {
  const { width } = WIDGET_FAMILY_SIZE[family] ?? WIDGET_FAMILY_SIZE.medium
  if (width > 500) return 0.44
  if (width > 340) return 0.78
  return 1
}

function formatPushedAgo(ms: number): string {
  const rel = ago(new Date(ms).toISOString())
  return rel === 'now' || rel === 'just now' ? 'Pushed just now' : `Pushed ${rel} ago`
}

function fallbackSnapshot(summary: WidgetSummary): WidgetSnapshot {
  if (summary.latest_snapshot) return summary.latest_snapshot
  const now = Date.now()
  return {
    widget_id: summary.id,
    rev: summary.rev,
    generated_ms: now,
    layout: summary.layout,
    data: isStaticDataSource(summary.data) ? summary.data.static : {},
    stale_after_ms: now + Math.max(summary.refresh.min_interval_secs * 2, 1800) * 1000,
  }
}

export type WidgetCardProps = {
  summary: WidgetSummary
  appearance: 'dark' | 'light'
  onOpenDeck: (deckId: string) => void
  onDelete: (summary: WidgetSummary) => void
  onButtonIntent?: (widgetId: string, intent: ButtonIntent) => void
}

export function WidgetCard({
  summary,
  appearance,
  onOpenDeck,
  onDelete,
  onButtonIntent,
}: WidgetCardProps) {
  const families = summary.families.length > 0 ? summary.families : (['medium'] as WidgetFamily[])
  const [selectedFamily, setSelectedFamily] = useState<WidgetFamily>(families[0]!)
  const activeFamily = families.includes(selectedFamily) ? selectedFamily : families[0]!
  const snapshot = useMemo(() => fallbackSnapshot(summary), [summary])
  const lastPushMs = toNumberMs(summary.last_push_ms)
  const scale = previewScaleForFamily(activeFamily)
  const deckSource = isDeckDataSource(summary.data) ? summary.data : null

  return (
    <div
      data-widget-card={summary.id}
      className="flex flex-col gap-3 rounded-xl border border-border-subtle bg-bg-elevated/60 p-4"
    >
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <h4 className="truncate text-sm font-semibold text-fg-primary">{summary.name}</h4>
            <span className="rounded bg-bg-subtle px-1.5 py-0.5 font-mono text-[11px] text-fg-secondary">
              rev {summary.rev}
            </span>
          </div>
          <div className="mt-1 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-fg-secondary">
            {deckSource ? (
              <button
                type="button"
                onClick={() => onOpenDeck(deckSource.deck)}
                className="inline-flex items-center gap-1 text-fg-secondary transition-colors hover:text-fg-primary"
                title={`Open deck ${deckSource.deck}`}
              >
                <Layers className="size-3.5 shrink-0" />
                <span className="truncate max-w-[180px]">
                  {deckSource.deck}
                  {deckSource.key ? `.${deckSource.key}` : ''}
                </span>
                <ExternalLink className="size-3 shrink-0 opacity-70" />
              </button>
            ) : isStaticDataSource(summary.data) ? (
              <span className="inline-flex items-center gap-1">
                <Smartphone className="size-3.5 shrink-0" />
                Static data
              </span>
            ) : (
              <span>No data binding</span>
            )}
            <span className="inline-flex items-center gap-1">
              <Clock className="size-3.5 shrink-0" />
              {lastPushMs !== null ? formatPushedAgo(lastPushMs) : 'Not pushed yet'}
            </span>
            <span className="font-mono text-[11px] text-fg-tertiary">
              {summary.pushes_today}/{summary.daily_budget} pushes today
            </span>
          </div>
        </div>
        <Button
          variant="ghost"
          size="icon-sm"
          onClick={() => onDelete(summary)}
          aria-label={`Delete widget ${summary.name}`}
          title="Delete widget"
          className="shrink-0 text-fg-secondary hover:text-danger"
        >
          <Trash2 className="size-4" />
        </Button>
      </div>

      {/* Rendered preview stage */}
      <div className="flex min-h-[190px] items-center justify-center overflow-x-auto rounded-lg border border-border-subtle/70 bg-bg-subtle/60 p-4">
        <WidgetFrame
          snapshot={snapshot}
          family={activeFamily}
          appearance={appearance}
          scale={scale}
          onButtonIntent={onButtonIntent ? (intent) => onButtonIntent(summary.id, intent) : undefined}
        />
      </div>

      {/* Footer: family pills + any error */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-1" role="group" aria-label="Preview size">
          {families.map((fam) => {
            const active = fam === activeFamily
            return (
              <button
                key={fam}
                type="button"
                onClick={() => setSelectedFamily(fam)}
                aria-pressed={active}
                className={
                  active
                    ? 'rounded-md border border-border-default bg-bg-elevated px-2 py-0.5 text-[11px] font-semibold text-fg-primary shadow-xs'
                    : 'rounded-md border border-transparent px-2 py-0.5 text-[11px] font-medium text-fg-secondary hover:bg-bg-subtle hover:text-fg-primary'
                }
              >
                {WIDGET_FAMILY_LABEL[fam] ?? fam}
              </button>
            )
          })}
        </div>
        <span className="font-mono text-[11px] text-fg-tertiary">
          min {Math.round(summary.refresh.min_interval_secs / 60)}m
        </span>
      </div>

      {summary.last_error && (
        <div className="flex items-start gap-1.5 rounded-md bg-danger/10 px-2.5 py-1.5 text-xs text-danger">
          <AlertCircle className="mt-0.5 size-3.5 shrink-0" />
          <span className="min-w-0 break-words">{summary.last_error}</span>
        </div>
      )}
    </div>
  )
}

export type WidgetsSettingsTabProps = {
  /** Optional injected list/delete/action handlers for tests and fixtures. */
  itemsOverride?: WidgetSummary[]
  onDeleteOverride?: (id: string) => Promise<void>
}

/** Settings tab entry point (satisfies `SettingsTab['Component']`). */
export function WidgetsTab() {
  return <WidgetsSettingsTab />
}

/** Settings › General › Widgets: lists all mesh-synced agent-made iOS widgets with live preview and delete. */
export function WidgetsSettingsTab({
  itemsOverride,
  onDeleteOverride,
}: WidgetsSettingsTabProps = {}) {
  const client = useConnection((st) => st.client)
  const qc = useQueryClient()
  const navigate = useNavigate()
  const [previewAppearance, setPreviewAppearance] = useState<'dark' | 'light'>(detectAppearance)
  const [confirmDelete, setConfirmDelete] = useState<WidgetSummary | null>(null)
  const [deleting, setDeleting] = useState(false)

  const listQuery = useQuery({
    queryKey: WIDGETS_QUERY_KEY,
    enabled: !itemsOverride && Boolean(client),
    queryFn: async () => {
      if (!client) return []
      return client.call<WidgetSummary[]>('widget_list', [])
    },
    retry: false,
  })

  // Live refresh when any agent creates, updates, deletes, or pushes a widget.
  useEffect(() => {
    if (itemsOverride) return
    const subscribe = on as unknown as RawOn
    return subscribe(WIDGETS_CHANGED_TOPIC, 'WidgetChanged', () => {
      void qc.invalidateQueries({ queryKey: WIDGETS_QUERY_KEY })
    })
  }, [itemsOverride, qc])

  const items = itemsOverride ?? listQuery.data ?? []

  const handleDelete = async () => {
    if (!confirmDelete) return
    setDeleting(true)
    try {
      if (onDeleteOverride) {
        await onDeleteOverride(confirmDelete.id)
      } else if (client) {
        await client.call<boolean>('widget_delete', [confirmDelete.id])
        await qc.invalidateQueries({ queryKey: WIDGETS_QUERY_KEY })
      }
      toast.message(`Deleted widget "${confirmDelete.name}"`)
      setConfirmDelete(null)
    } catch (err) {
      toast.error(err instanceof Error ? err.message : 'Failed to delete widget')
    } finally {
      setDeleting(false)
    }
  }

  const handleButtonIntent = async (widgetId: string, intent: ButtonIntent) => {
    if (intent.kind === 'open_url') {
      if (intent.url.startsWith('theuth://decks/')) {
        const deckId = intent.url.slice('theuth://decks/'.length).split('/')[0]
        if (deckId) void navigate({ to: '/decks/$id', params: { id: deckId } })
      } else if (intent.url.startsWith('https://') || intent.url.startsWith('http://')) {
        void openLink(intent.url)
      }
      return
    }
    if (intent.kind === 'deck_action' && client) {
      try {
        await client.call('widget_action', [widgetId, intent.deck, intent.action, intent.args ?? null])
        toast.message(`Triggered "${intent.action}" on ${intent.deck}`)
      } catch (err) {
        toast.error(err instanceof Error ? err.message : 'Widget action failed')
      }
    }
  }

  return (
    <Section
      title="Widgets"
      actions={
        <div className="flex items-center gap-1.5">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => setPreviewAppearance((a) => (a === 'dark' ? 'light' : 'dark'))}
            title={`Switch widget previews to ${previewAppearance === 'dark' ? 'light' : 'dark'} appearance`}
          >
            {previewAppearance === 'dark' ? <Sun className="size-3.5" /> : <Moon className="size-3.5" />}
            <span>{previewAppearance === 'dark' ? 'Light' : 'Dark'}</span>
          </Button>
          {!itemsOverride && (
            <Button
              variant="outline"
              size="sm"
              onClick={() => void listQuery.refetch()}
              disabled={listQuery.isFetching}
            >
              <RefreshCw className={`size-3.5 ${listQuery.isFetching ? 'animate-spin' : ''}`} />
              <span>Refresh</span>
            </Button>
          )}
        </div>
      }
    >
      <p className="mb-4 text-[13px] text-fg-secondary">
        Declarative iOS and iPadOS Home Screen widgets authored by your agents and synced across your mesh.
        Add the theuth widget on your device, then tap <span className="font-medium text-fg-primary">Edit Widget</span> to pick one.
      </p>

      {listQuery.isError && !itemsOverride ? (
        <div className="rounded-lg border border-danger/30 bg-danger/10 p-3 text-sm text-danger">
          Could not load widgets: {listQuery.error instanceof Error ? listQuery.error.message : 'unknown error'}
        </div>
      ) : items.length === 0 ? (
        <Empty>
          No widgets yet. Ask any agent in chat — for example, &ldquo;Make me a widget with my next meeting&rdquo; or &ldquo;Build a CI health widget from my deck&rdquo;.
        </Empty>
      ) : (
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          {items.map((summary) => (
            <WidgetCard
              key={summary.id}
              summary={summary}
              appearance={previewAppearance}
              onOpenDeck={(deckId) => void navigate({ to: '/decks/$id', params: { id: deckId } })}
              onDelete={setConfirmDelete}
              onButtonIntent={handleButtonIntent}
            />
          ))}
        </div>
      )}

      <AlertDialog open={Boolean(confirmDelete)} onOpenChange={(open) => !open && setConfirmDelete(null)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete widget &ldquo;{confirmDelete?.name}&rdquo;?</AlertDialogTitle>
            <AlertDialogDescription>
              This removes the widget across your mesh and stops Deck frame pushes to paired devices.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
            <AlertDialogAction onClick={() => void handleDelete()} disabled={deleting}>
              {deleting ? 'Deleting…' : 'Delete widget'}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </Section>
  )
}
