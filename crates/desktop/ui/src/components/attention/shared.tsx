// 101 + T-815 Variant B: shared reading-view primitives — alignment container, non-collapsing
// inline-size scrolling Body, editorial AskHeader with WhyPill & inline context slot, slim IfWrong
// ribbon, single-row ActionDock, MoreActionsMenu, OptionCards, PrioritySelect, and useResolved.
import { Link, useNavigate } from '@tanstack/react-router'
import { Clock, ExternalLink, EyeOff, Forward, Link2, MoreHorizontal } from 'lucide-react'
import { createContext, type ReactNode, useContext, useRef } from 'react'
import { snoozeUntil } from '@/components/hud/model'
import { Button } from '@/components/ui/button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { useIsMobile } from '@/hooks/use-mobile'
import { attentionDeepLink } from '@/lib/deep-links'
import { copyDeepLink } from '@/lib/open-deep-link'
import { cn } from '@/lib/utils'
import { useQuerySupport } from '@/rpc/capabilities'
import type { AttentionItem, Packet, Priority } from '@/rpc/bindings/method.roster.output'
import { SNOOZE_PRESETS, SnoozeDismiss, TONE_NEUTRAL } from './actions'
import { chipLabel, dismissHint, dismissLabel } from './labels'
import { laneOf, nextItemAfter } from './model'
import { useAttentionView } from './Page'
import { useAttentionBulk, useInboxActions } from './queries'

/**
 * Variant B reading measure: 740 px inner column on wide desktop (828 − 2×44) and iPad (796 − 2×28),
 * full width with 16 px side padding on phone. Shared by Body, IfWrong ribbon, and sticky ActionBar so
 * every edge aligns vertically down the reading column.
 */
export const READING_CONTAINER = 'mx-auto w-full max-w-[796px] px-4 sm:px-7 min-[1180px]:max-w-[828px] min-[1180px]:px-11'

/** Context slot provided by ReadingView/PeekPane to inject the `<1180px` inline context disclosure under AskHeader. */
export const ReadingContextSlot = createContext<ReactNode>(null)

export function InlineContextSlot() {
  const slot = useContext(ReadingContextSlot)
  return slot ? <>{slot}</> : null
}

/**
 * 101 D11 / 207 review 13: where the pane goes once `item` left the list — desktop/iPad: the item after it in the
 * list as shown (filter and sort applied), else the one before it, else `/attention`; phones: back to the list.
 * Computed while the item is still listed (actions take it out of the cache before they resolve).
 */
export function useResolved(item: AttentionItem): () => void {
  const navigate = useNavigate()
  const mobile = useIsMobile()
  const entries = useAttentionView()?.entries
  const next = useRef<string | null>(null)
  if (entries?.some((e) => (e.type === 'item' ? e.item.id === item.id : e.items.some((i) => i.id === item.id)))) {
    next.current = nextItemAfter(entries, item.id)
  }
  return () => {
    const id = mobile ? null : next.current
    // `search: true` keeps `?sim=` / `?mock=` alive in dev; in the app the route carries no search.
    void (id ? navigate({ to: '/attention/$id', params: { id }, search: true }) : navigate({ to: '/attention', search: true }))
  }
}

export function Chip({ kind, id = '', stop = null }: { kind: AttentionItem['kind']; id?: string; stop?: AttentionItem['stop'] }) {
  return (
    <span className="inline-flex h-[21px] items-center rounded-full bg-layer-2 px-2 text-[10.5px] font-semibold tracking-[0.04em] text-fg-secondary uppercase">
      {chipLabel({ id, kind, stop })}
    </span>
  )
}

/** Right-aligned "Why here" pill inside the ask header metadata row (replaces the old standalone Why band). */
export function WhyPill({ item }: { item: AttentionItem }) {
  const lane = laneOf(item)
  const stopped = lane === 'stopped'
  const text = item.why_here?.trim() || (lane === 'when_you_can' ? 'When you can' : lane === 'digest' ? 'Since you looked' : null)
  if (!text) return null
  return (
    <span
      data-testid="why-pill"
      className={cn(
        'ml-auto inline-flex items-center rounded-[6px] px-2 py-0.5 text-[11.5px] tabular-nums',
        stopped ? 'bg-danger-bg font-semibold text-danger' : 'bg-layer-2 font-medium text-fg-secondary',
      )}
    >
      {text}
    </span>
  )
}

/**
 * Variant B editorial ask header: metadata strip (kind chip, optional task key, risk/deadline tags,
 * asker & age, right-aligned WhyPill), large reading title, optional lead line, and the `<1180px`
 * inline context disclosure directly beneath.
 */
export function AskHeader({
  item,
  taskKey,
  tags,
  meta,
  title,
  lead,
}: {
  item: AttentionItem
  taskKey?: string | null
  tags?: ReactNode
  meta?: ReactNode
  title: ReactNode
  lead?: ReactNode
}) {
  return (
    <>
      <section className="flex flex-col gap-2.5">
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1.5 text-xs text-fg-tertiary">
          <Chip kind={item.kind} id={item.id} stop={item.stop} />
          {taskKey && (
            <span data-slot="task-key" className="rounded bg-layer-2 px-1.5 py-px font-mono text-[11px] font-semibold text-fg-secondary">
              {taskKey}
            </span>
          )}
          {tags}
          {meta}
          <WhyPill item={item} />
        </div>
        <h1 className="text-[20px] leading-[1.22] font-semibold tracking-[-0.022em] text-foreground sm:text-[26px]">{title}</h1>
        {lead && <div className="text-[14.5px] leading-[1.55] text-fg-secondary">{lead}</div>}
      </section>
      <InlineContextSlot />
    </>
  )
}

/**
 * The scrolling column every screen shares: 740 px reading measure, padded, `container-type: inline-size`
 * (never `size`, which sets `contain: size` and collapses to 0 px inside auto-height containers).
 */
export function Body({ children }: { children: ReactNode }) {
  return (
    <div data-testid="attention-body" className="min-h-0 flex-1 overflow-y-auto [container-type:inline-size]">
      <div className={cn(READING_CONTAINER, 'flex flex-col gap-6 pt-4 pb-7 sm:pt-6 sm:pb-8 min-[1180px]:pt-8 min-[1180px]:pb-10')}>
        {children}
      </div>
    </div>
  )
}

export function SectionTitle({ children, right }: { children: ReactNode; right?: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-2">
      <h3 className="text-[11px] font-semibold tracking-[0.06em] text-fg-tertiary uppercase">{children}</h3>
      {right}
    </div>
  )
}

/** Open task · Snooze ▾ · Dismiss — shared footer helper for screens using ActionBar directly. */
export function Footer({ item, onResolved, children }: { item: AttentionItem; onResolved: () => void; children?: ReactNode }) {
  return (
    <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1.5">
      {children}
      {item.task && (
        <Button asChild variant="ghost" size="sm" className={TONE_NEUTRAL}>
          <Link to="/tasks/$id" params={{ id: item.task }}>
            Open task
          </Link>
        </Button>
      )}
      <SnoozeDismiss item={item} size="sm" onResolved={onResolved} />
    </div>
  )
}

/**
 * 132 D2 + Variant B: `Packet.if_wrong` as a slim one-line ribbon above the sticky action bar.
 */
export function IfWrong({ text }: { text: string | null | undefined }) {
  if (!text) return null
  return (
    <div data-testid="if-wrong-ribbon" className="border-b border-border-subtle bg-layer-2/50">
      <div className={cn(READING_CONTAINER, 'flex items-baseline gap-1.5 py-[7px] text-xs text-fg-secondary')}>
        <strong className="shrink-0 font-semibold text-foreground">If wrong:</strong>
        <span className="min-w-0 leading-snug">{text}</span>
      </div>
    </div>
  )
}

/**
 * Variant B sticky action dock: slim optional `IfWrong` ribbon + optional inline drawer (e.g. Send back)
 * + single-row primary/secondary action bar aligned with the 740 px reading column.
 */
export function ActionDock({
  ifWrong,
  drawer,
  primary,
  secondary,
}: {
  ifWrong?: string | null
  drawer?: ReactNode
  primary: ReactNode
  secondary?: ReactNode
}) {
  return (
    <footer data-testid="attention-action-dock" className="shrink-0 border-t border-border-default bg-layer-1">
      <IfWrong text={ifWrong} />
      {drawer && (
        <div className="border-b border-border-subtle bg-background/60">
          <div className={cn(READING_CONTAINER, 'py-2.5')}>{drawer}</div>
        </div>
      )}
      <div
        data-testid="attention-action-bar"
        className={cn(
          READING_CONTAINER,
          'flex items-center gap-2 py-2.5 pb-[calc(0.625rem+var(--safe-bottom))] sm:py-3 sm:pb-[calc(0.75rem+var(--safe-bottom))]',
        )}
      >
        <div className="flex min-w-0 flex-1 items-center gap-2 sm:flex-initial">{primary}</div>
        {secondary && <div className="ml-auto flex shrink-0 items-center gap-1.5">{secondary}</div>}
      </div>
    </footer>
  )
}

/**
 * Overflow menu (`⋯`) at the right edge of the sticky action bar: houses mobile-hidden actions
 * (Snooze presets, Leave to agent / Dismiss, Open task, Send back…), task Priority picker, and
 * Open session / Copy link.
 */
export function MoreActionsMenu({
  item,
  onResolved,
  onSendBack,
  onDismiss,
  showPriority = false,
  showOpenTask = false,
  showDismissAlways = false,
}: {
  item: AttentionItem
  onResolved: () => void
  onSendBack?: () => void
  onDismiss?: () => void
  showPriority?: boolean
  showOpenTask?: boolean
  showDismissAlways?: boolean
}) {
  const bulk = useAttentionBulk()
  const act = useInboxActions()
  const leaves = useQuerySupport(['attention_dismiss_many'])
  const label = dismissLabel(item, leaves)
  const done = (p: Promise<{ resolution: string }[]>) => void p.then((outs) => outs.some((o) => o.resolution !== 'failed') && onResolved())
  const runDismiss = () => {
    if (onDismiss) onDismiss()
    else done(bulk.dismiss([item.id]))
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label="More actions"
          title="More actions"
          className="h-10 w-9 shrink-0 rounded-lg text-fg-secondary hover:bg-layer-2 hover:text-foreground sm:size-8"
        >
          <MoreHorizontal className="size-4" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-44">
        {onSendBack && item.session && (
          <DropdownMenuItem className="sm:hidden" onSelect={onSendBack}>
            Send back…
          </DropdownMenuItem>
        )}
        {showOpenTask && item.task && (
          <DropdownMenuItem asChild className="sm:hidden">
            <Link to="/tasks/$id" params={{ id: item.task }}>
              Open task
            </Link>
          </DropdownMenuItem>
        )}
        <DropdownMenuLabel className="text-[10.5px] font-semibold tracking-wider text-fg-tertiary uppercase sm:hidden">
          Snooze
        </DropdownMenuLabel>
        {SNOOZE_PRESETS.map((p) => (
          <DropdownMenuItem key={p.preset} className="sm:hidden" onSelect={() => done(bulk.snooze([item.id], snoozeUntil(p.preset)))}>
            <Clock className="size-3.5" />
            {p.label}
          </DropdownMenuItem>
        ))}
        {showPriority && item.task && (
          <>
            <DropdownMenuSeparator className="sm:hidden" />
            <DropdownMenuLabel className="text-[10.5px] font-semibold tracking-wider text-fg-tertiary uppercase">
              Priority ({item.priority ?? 'medium'})
            </DropdownMenuLabel>
            {PRIORITIES.map((p) => (
              <DropdownMenuItem
                key={p}
                disabled={act.priority.isPending}
                onSelect={() => act.priority.mutate({ id: item.task as string, priority: p })}
              >
                <span className={cn('capitalize', (item.priority ?? 'medium') === p && 'font-semibold text-foreground')}>{p}</span>
              </DropdownMenuItem>
            ))}
          </>
        )}
        {item.session && (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem asChild>
              <Link to="/c/$session" params={{ session: item.session }}>
                <ExternalLink className="size-3.5" />
                Open session
              </Link>
            </DropdownMenuItem>
          </>
        )}
        <DropdownMenuItem onSelect={() => void copyDeepLink(attentionDeepLink(item.id), 'attention link')}>
          <Link2 className="size-3.5" />
          Copy link
        </DropdownMenuItem>
        <DropdownMenuSeparator className={showDismissAlways ? undefined : 'sm:hidden'} />
        <DropdownMenuItem
          className={cn('text-danger focus:text-danger', !showDismissAlways && 'sm:hidden')}
          title={dismissHint(item, leaves)}
          onSelect={runDismiss}
        >
          {label === 'Dismiss' ? <EyeOff className="size-3.5" /> : <Forward className="size-3.5" />}
          {label}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/**
 * The option cards of a decision (101 D8) and of a review's next moves (132 D3): Variant B radio card with
 * custom dot, bold title, info-tinted `Recommended` tag, description, and optional `1`/`2`/`3` keycap on desktop.
 */
export function OptionCards({
  options,
  picked,
  recommended,
  onPick,
  showNumbers = true,
}: {
  options: Packet['options']
  picked: number | null
  recommended: number | null | undefined
  onPick: (i: number) => void
  showNumbers?: boolean
}) {
  return (
    <div className="flex flex-col gap-2">
      {options.map((c, i) => {
        const on = picked === i
        return (
          <button
            key={c.label}
            type="button"
            aria-pressed={on}
            onClick={() => onPick(i)}
            className={cn(
              'flex w-full items-start gap-3 rounded-[10px] border px-4 py-3 text-left transition-colors',
              on
                ? 'border-fg-accent bg-fg-accent/10 shadow-[inset_0_0_0_1px_var(--fg-accent)]'
                : 'border-border-default bg-layer-1 hover:bg-layer-2/55',
            )}
          >
            <span
              aria-hidden
              className={cn(
                'mt-0.5 inline-flex size-[17px] shrink-0 items-center justify-center rounded-full border-[1.5px]',
                on ? 'border-fg-accent' : 'border-border-strong',
              )}
            >
              {on && <span className="size-[9px] rounded-full bg-fg-accent" />}
            </span>
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="flex flex-wrap items-center gap-2">
                <span className="text-[14px] font-semibold text-foreground">{c.label}</span>
                {recommended === i && (
                  <span className="inline-flex h-[18px] items-center rounded-[5px] bg-info-bg px-1.5 text-[9.5px] font-semibold tracking-[0.04em] text-info uppercase">
                    Recommended
                  </span>
                )}
              </span>
              {c.description && <span className="mt-0.5 text-[13px] leading-[1.45] text-fg-secondary">{c.description}</span>}
            </span>
            {showNumbers && i < 9 && (
              <kbd className="mt-0.5 hidden h-[19px] min-w-[19px] shrink-0 items-center justify-center rounded border border-b-2 border-border-default px-1 font-mono text-[10px] text-fg-tertiary sm:inline-flex">
                {i + 1}
              </kbd>
            )}
          </button>
        )
      })}
    </div>
  )
}

export const PRIORITIES: readonly Priority[] = ['urgent', 'high', 'medium', 'low']

/**
 * 132 D4: the task's priority (owner-set overrides desks) — `task_update(task, { priority })`, then the inbox
 * refetches (the engine re-ranks). Only task-born items have one; the control renders nothing otherwise.
 */
export function PrioritySelect({ item }: { item: AttentionItem }) {
  const act = useInboxActions()
  if (!item.task) return null
  const task = item.task
  return (
    <Select value={item.priority ?? 'medium'} onValueChange={(v) => act.priority.mutate({ id: task, priority: v as Priority })} disabled={act.priority.isPending}>
      <SelectTrigger size="sm" aria-label="Priority" className="h-7 gap-1 border-0 bg-transparent px-2 text-xs shadow-none hover:bg-layer-2 dark:bg-transparent">
        <span className="text-fg-tertiary">Priority</span>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {PRIORITIES.map((p) => (
          <SelectItem key={p} value={p}>
            {p}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  )
}
