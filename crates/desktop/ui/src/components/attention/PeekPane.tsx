// T-815 Variant B: Full-Width Reading Focus view for an open Attention Inbox item.
// - Top Queue & Breadcrumb Bar: `< Inbox` · `↑ N of M · Lane ↓` stepper · `Open session ↗` · `Hide/Show context` · `Copy link`
// - Keyboard navigation: J/↓ next item, K/↑ previous item, Esc back to Inbox.
// - Main 740 px editorial reading stage (`<Screen />`, unified — no Overview/Full-details split).
// - Collapsible 276 px right Context Rail on wide desktop (≥ 1180 px) carrying Asker, Mission, Progress,
//   "Where it sits" tree, and Details; folds into an inline `<details>` disclosure on iPad & phone (< 1180 px).
import { Link, useNavigate } from '@tanstack/react-router'
import { Check, ChevronDown, ChevronLeft, ChevronUp, ExternalLink, Link2 } from 'lucide-react'
import { useEffect, useMemo, useState } from 'react'
import { SidebarLead } from '@/components/nav/SectionBand'
import { itemHome } from '@/components/tasks/home'
import { useMesh, useTask, useTasks } from '@/components/tasks/queries'
import { useInsideTile } from '@/components/tiles/tile-context'
import { Button } from '@/components/ui/button'
import { useOptionalSidebar } from '@/components/ui/sidebar'
import { attentionDeepLink } from '@/lib/deep-links'
import { isMacDesktop } from '@/lib/hotkeys'
import { copyDeepLink } from '@/lib/open-deep-link'
import { cornerPad } from '@/lib/sidebar-corner'
import { cn } from '@/lib/utils'
import type { AttentionItem, AttentionLane } from '@/rpc/bindings/method.roster.output'
import { effortBgClass, effortGlyph } from './effort-style'
import {
  askerOf,
  effortChain,
  effortOf,
  entryItems,
  formatWaitSpan,
  laneOf,
  waitSinceMs,
  waitingBehindOf,
} from './model'
import { useAttentionView } from './Page'
import { Screen } from './Screen'
import { ReadingContextSlot } from './shared'

const LANE_LABEL: Record<AttentionLane, string> = {
  stopped: 'Stopped on you',
  when_you_can: 'When you can',
  digest: 'Since you looked',
}

/** Interactive elements that own J/K/Arrow keys. */
const STEP_BLOCKED =
  'button,a,input,textarea,select,[contenteditable="true"],[role="menu"],[role="menuitem"],[role="dialog"],[role="combobox"],[role="listbox"],[role="option"],[role="checkbox"]'

/** Only text inputs and overlays own Escape; focused buttons still let Esc go back to Inbox. */
const ESC_BLOCKED = 'input,textarea,select,[contenteditable="true"],[role="menu"],[role="dialog"],[role="listbox"],[role="combobox"]'

function RailLabel({ children }: { children: string }) {
  return <h4 className="mb-1.5 text-[10.5px] font-semibold tracking-[0.06em] text-fg-tertiary uppercase">{children}</h4>
}

/** Owner-rooted hierarchy tree (`you → effort chain → asker [asks you] + waiting_behind`). */
function WhereItSits({ item }: { item: AttentionItem }) {
  const effort = effortOf(item)
  const asker = askerOf(item)
  const chain = effortChain([item], effort)
  const waiting = waitingBehindOf(item)
  const isStopped = laneOf(item) === 'stopped'

  // Avoid duplicating asker at the end of chain if chain already ends with asker.role.
  const ancestors =
    chain.length > 1 && chain.at(-1)?.toLowerCase() === asker.role.toLowerCase() ? chain.slice(0, -1) : chain

  return (
    <div className="font-sans text-[12.5px] leading-[1.85]">
      {ancestors.map((seg, depth) => (
        <div key={`${seg}-${depth}`} className="flex items-center">
          {depth > 0 && (
            <span
              aria-hidden
              className="inline-block text-border-strong"
              style={{ paddingLeft: `${(depth - 1) * 11}px`, width: `${depth * 11 + 8}px` }}
            >
              └
            </span>
          )}
          <span className="truncate text-foreground">{seg}</span>
          {depth === 1 && effort.kind === 'desk' && <span className="ml-1.5 shrink-0 text-[11px] text-fg-tertiary">desk</span>}
          {depth > 0 && depth === ancestors.length - 1 && effort.kind !== 'desk' && (
            <span className="ml-1.5 shrink-0 text-[11px] text-fg-tertiary">effort</span>
          )}
        </div>
      ))}
      <div className="flex items-center gap-1">
        <span
          aria-hidden
          className="inline-block text-border-strong"
          style={{ paddingLeft: `${Math.max(0, ancestors.length - 1) * 11}px`, width: `${ancestors.length * 11 + 8}px` }}
        >
          {waiting.length > 0 ? '├' : '└'}
        </span>
        <strong className="truncate font-semibold text-foreground">{asker.role}</strong>
        {isStopped && (
          <span className="inline-flex h-4 shrink-0 items-center rounded-[4px] bg-danger-bg px-1.5 text-[9px] font-semibold tracking-wide text-danger uppercase">
            asks you
          </span>
        )}
      </div>
      {waiting.map((w, idx) => (
        <div key={w.session} className="flex items-center gap-1">
          <span
            aria-hidden
            className="inline-block text-border-strong"
            style={{ paddingLeft: `${Math.max(0, ancestors.length - 1) * 11}px`, width: `${ancestors.length * 11 + 8}px` }}
          >
            {idx === waiting.length - 1 ? '└' : '├'}
          </span>
          <span className="truncate text-foreground">{w.role}</span>
          <span className="shrink-0 text-[11px] text-fg-tertiary">(waiting)</span>
        </div>
      ))}
    </div>
  )
}

/** Inline collapsible context disclosure shown on iPad & phone (< 1180 px) where the right rail folds away. */
function InlineContextDisclosure({ item, now }: { item: AttentionItem; now: number }) {
  const effort = effortOf(item)
  const asker = askerOf(item)
  const wait = formatWaitSpan(Math.max(0, now - waitSinceMs(item)))
  const project = effort.project ?? item.project

  return (
    <details
      data-testid="inline-context"
      className="group overflow-hidden rounded-[9px] border border-border-default bg-layer-1 min-[1180px]:hidden"
    >
      <summary className="flex cursor-pointer list-none items-center gap-2 px-3 py-2 text-[12.5px] font-medium text-fg-secondary [&::-webkit-details-marker]:hidden">
        <span
          aria-hidden
          className={cn(
            'inline-flex size-4 shrink-0 items-center justify-center rounded-[4px] text-[9px] font-bold text-primary-foreground',
            effortBgClass(effort.hue),
          )}
        >
          {effortGlyph(effort.hue)}
        </span>
        <strong className="truncate font-semibold text-foreground">{asker.role}</strong>
        <span className="min-w-0 truncate text-fg-secondary">
          · {effort.name}
          {asker.todo && asker.todo.length >= 2 ? ` · ${asker.todo[0]}/${asker.todo[1]}` : ''}
        </span>
        <span className="ml-auto inline-flex shrink-0 items-center gap-0.5 text-xs text-fg-tertiary">
          Context
          <ChevronDown className="size-3.5 transition-transform group-open:rotate-180" />
        </span>
      </summary>
      <div className="flex flex-col gap-3 border-t border-border-subtle px-3 py-3 text-[12.5px] text-fg-secondary">
        {asker.mission && (
          <div>
            <strong className="font-semibold text-foreground">Mission: </strong>
            {asker.mission}
          </div>
        )}
        {asker.todo && asker.todo.length >= 2 && (
          <div>
            <div className="mb-1 flex items-center justify-between text-[11px] font-semibold tracking-[0.04em] text-fg-tertiary uppercase">
              <span>
                Progress · {asker.todo[0]} of {asker.todo[1]}
              </span>
            </div>
            <div className="h-1.5 w-full overflow-hidden rounded-full bg-layer-2">
              <div
                className="h-full rounded-full bg-success"
                style={{ width: `${Math.min(100, Math.round((asker.todo[0] / Math.max(1, asker.todo[1])) * 100))}%` }}
              />
            </div>
            {asker.status && <p className="mt-1 text-xs text-fg-tertiary">{asker.status}</p>}
          </div>
        )}
        <div>
          <RailLabel>Where it sits</RailLabel>
          <WhereItSits item={item} />
        </div>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-border-subtle pt-2 text-xs text-fg-tertiary">
          {asker.harness && (
            <span>
              Harness: <span className="font-mono text-foreground">{asker.harness}</span>
            </span>
          )}
          {project && (
            <span>
              Project: <span className="font-medium text-foreground">{project}</span>
            </span>
          )}
          <span className="tabular-nums">
            Waiting: <span className="font-medium text-foreground">{wait}</span>
          </span>
          {item.priority && (
            <span className="capitalize">
              Priority: <span className="font-medium text-foreground">{item.priority}</span>
            </span>
          )}
          {item.session && (
            <Link to="/c/$session" params={{ session: item.session }} className="ml-auto font-medium text-fg-accent hover:underline">
              Open session ↗
            </Link>
          )}
        </div>
      </div>
    </details>
  )
}

/** Right collapsible Context Rail shown on wide desktop (≥ 1180 px). */
function ContextRail({ item, now }: { item: AttentionItem; now: number }) {
  const effort = effortOf(item)
  const asker = askerOf(item)
  const wait = formatWaitSpan(Math.max(0, now - waitSinceMs(item)))
  const project = effort.project ?? item.project
  const task = useTask(item.task ?? '', item.task !== null)
  const on = itemHome(item.task, useTasks().data, useMesh().data)
  const pct =
    asker.todo && asker.todo.length >= 2
      ? Math.min(100, Math.round((asker.todo[0] / Math.max(1, asker.todo[1])) * 100))
      : null

  return (
    <aside
      data-testid="context-rail"
      aria-label="Agent context"
      className="hidden w-[276px] shrink-0 flex-col gap-5 overflow-y-auto border-l border-border-subtle bg-layer-1 px-5 py-5.5 min-[1180px]:flex"
    >
      <div className="flex items-center gap-2.5">
        <span
          aria-hidden
          className={cn(
            'inline-flex size-7 shrink-0 items-center justify-center rounded-[7px] text-xs font-bold text-primary-foreground',
            effortBgClass(effort.hue),
          )}
        >
          {effortGlyph(effort.hue)}
        </span>
        <div className="min-w-0 flex-1">
          <div className="truncate text-sm font-semibold text-foreground">{asker.role}</div>
          <div className="truncate text-xs text-fg-tertiary">{effort.name}</div>
        </div>
      </div>

      {asker.mission && (
        <section>
          <RailLabel>Mission</RailLabel>
          <p className="text-[12.5px] leading-[1.55] text-fg-secondary">{asker.mission}</p>
        </section>
      )}

      {asker.todo && asker.todo.length >= 2 && pct !== null && (
        <section>
          <RailLabel>{`Progress · ${asker.todo[0]} of ${asker.todo[1]}`}</RailLabel>
          <div className="my-1.5 h-1.5 w-full overflow-hidden rounded-full bg-layer-2">
            <div className="h-full rounded-full bg-success transition-all" style={{ width: `${pct}%` }} />
          </div>
          {asker.status && <p className="text-xs leading-relaxed text-fg-tertiary">{asker.status}</p>}
        </section>
      )}

      {!asker.todo && asker.status && (
        <section>
          <RailLabel>Status</RailLabel>
          <p className="text-[12.5px] leading-[1.55] text-fg-secondary">{asker.status}</p>
        </section>
      )}

      <section>
        <RailLabel>Where it sits</RailLabel>
        <WhereItSits item={item} />
      </section>

      <section className="border-t border-border-subtle pt-3">
        <RailLabel>Details</RailLabel>
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1.5 text-xs">
          {asker.harness && (
            <>
              <dt className="text-fg-tertiary">Harness</dt>
              <dd className="truncate text-right font-mono text-[11.5px] font-medium text-foreground">{asker.harness}</dd>
            </>
          )}
          {project && (
            <>
              <dt className="text-fg-tertiary">Project</dt>
              <dd className="truncate text-right font-medium text-foreground">{project}</dd>
            </>
          )}
          <dt className="text-fg-tertiary">Waiting</dt>
          <dd className="text-right font-medium tabular-nums text-foreground">{wait}</dd>
          {item.priority && (
            <>
              <dt className="text-fg-tertiary">Priority</dt>
              <dd className="text-right font-medium capitalize text-foreground">{item.priority}</dd>
            </>
          )}
          {on && (
            <>
              <dt className="text-fg-tertiary">Home</dt>
              <dd className="truncate text-right font-medium text-foreground">{on}</dd>
            </>
          )}
          {item.task && (
            <>
              <dt className="text-fg-tertiary">Task</dt>
              <dd className="truncate text-right font-medium text-foreground">
                <Link to="/tasks/$id" params={{ id: item.task }} className="hover:underline">
                  {item.task_key ?? task.data?.key ?? 'Open task'}
                </Link>
              </dd>
            </>
          )}
        </dl>
      </section>
    </aside>
  )
}

/**
 * Variant B Full-Width Reading Focus view (exported as both `ReadingView` and `PeekPane` for compatibility
 * with existing route/test imports).
 */
export function ReadingView({ item, now }: { item: AttentionItem; now: number }) {
  const navigate = useNavigate()
  const view = useAttentionView()
  const sidebar = useOptionalSidebar()
  const mac = isMacDesktop()
  const insideTile = useInsideTile()
  const [railHidden, setRailHidden] = useState(false)
  const [copied, setCopied] = useState(false)

  // Flat ordered list of items across all visible inbox entries for stepper & J/K navigation.
  const queue = useMemo(() => {
    const flat = (view?.entries ?? []).flatMap(entryItems)
    const index = flat.findIndex((x) => x.id === item.id)
    const prevId = index > 0 ? (flat[index - 1]?.id ?? null) : null
    const nextId = index >= 0 && index < flat.length - 1 ? (flat[index + 1]?.id ?? null) : null
    const lane = laneOf(item)
    const laneItems = flat.filter((x) => laneOf(x) === lane)
    const laneIdx = laneItems.findIndex((x) => x.id === item.id)
    return {
      total: flat.length,
      index,
      prevId,
      nextId,
      laneLabel: LANE_LABEL[lane],
      lanePos: laneIdx >= 0 ? laneIdx + 1 : index >= 0 ? index + 1 : 0,
      laneTotal: laneIdx >= 0 ? laneItems.length : flat.length,
    }
  }, [view?.entries, item])

  const goBack = () => void navigate({ to: '/attention', search: {} })
  const goTo = (id: string | null) => {
    if (!id) return
    void navigate({ to: '/attention/$id', params: { id }, search: {} })
  }

  // Global keyboard shortcuts for reading focus: J/ArrowDown next, K/ArrowUp previous, Escape back to queue.
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey) return
      const target = e.target instanceof Element ? e.target : null
      if (e.key === 'Escape') {
        if (e.shiftKey) return
        if (target?.closest(ESC_BLOCKED)) return
        e.preventDefault()
        goBack()
        return
      }
      if (target?.closest(STEP_BLOCKED)) return
      const k = e.key.length === 1 ? e.key.toLowerCase() : e.key
      if (k === 'j' || k === 'ArrowDown') {
        if (queue.nextId) {
          e.preventDefault()
          goTo(queue.nextId)
        }
      } else if (k === 'k' || k === 'ArrowUp') {
        if (queue.prevId) {
          e.preventDefault()
          goTo(queue.prevId)
        }
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [queue.prevId, queue.nextId])

  const copyLink = () => {
    void copyDeepLink(attentionDeepLink(item.id), 'attention link').then((ok) => {
      if (!ok) return
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    })
  }

  const inlineContext = useMemo(() => <InlineContextDisclosure item={item} now={now} />, [item, now])

  return (
    <div data-testid="attention-reading-view" className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-background">
      {/* Top Queue & Breadcrumb Bar */}
      <header
        data-tauri-drag-region={(!insideTile && mac) || undefined}
        className={cn(
          'flex h-[52px] shrink-0 items-center gap-2 border-b border-border-subtle bg-layer-1 px-3 sm:h-12 sm:gap-2.5 sm:px-5',
          !insideTile && mac && sidebar && cornerPad(sidebar),
        )}
      >
        {!insideTile && sidebar && !sidebar.isMobile && <SidebarLead />}
        <button
          type="button"
          data-testid="reading-back"
          onClick={goBack}
          className="inline-flex h-[30px] shrink-0 items-center gap-1 rounded-[7px] border border-border-default bg-background pr-2.5 pl-1.5 text-[12.5px] font-medium text-foreground transition-colors hover:bg-layer-2"
        >
          <ChevronLeft className="size-3.5" />
          Inbox
        </button>

        {queue.laneTotal > 0 && queue.lanePos > 0 && (
          <div
            role="group"
            aria-label="Queue navigation"
            data-testid="queue-stepper"
            className="inline-flex shrink-0 items-center gap-0.5 rounded-[8px] border border-border-subtle bg-background p-0.5"
          >
            <button
              type="button"
              aria-label="Previous item"
              title="Previous item (K / ↑)"
              disabled={!queue.prevId}
              onClick={() => goTo(queue.prevId)}
              className="inline-flex size-6 items-center justify-center rounded-[6px] text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-35"
            >
              <ChevronUp className="size-3.5" />
            </button>
            <span data-testid="queue-position" className="px-2 text-xs whitespace-nowrap text-fg-secondary tabular-nums">
              <strong className="font-semibold text-foreground">
                {queue.lanePos} of {queue.laneTotal}
              </strong>
              <span className="hidden sm:inline"> · {queue.laneLabel}</span>
            </span>
            <button
              type="button"
              aria-label="Next item"
              title="Next item (J / ↓)"
              disabled={!queue.nextId}
              onClick={() => goTo(queue.nextId)}
              className="inline-flex size-6 items-center justify-center rounded-[6px] text-fg-secondary transition-colors hover:bg-layer-2 hover:text-foreground disabled:pointer-events-none disabled:opacity-35"
            >
              <ChevronDown className="size-3.5" />
            </button>
          </div>
        )}

        <span className="flex-1" />

        <div className="flex shrink-0 items-center gap-1">
          {item.session && (
            <Button asChild size="xs" variant="ghost" className="hidden text-xs text-fg-secondary hover:text-foreground sm:inline-flex">
              <Link to="/c/$session" params={{ session: item.session }}>
                Open session
                <ExternalLink className="size-3" />
              </Link>
            </Button>
          )}
          <Button
            type="button"
            size="xs"
            variant="ghost"
            aria-pressed={!railHidden}
            onClick={() => setRailHidden((x) => !x)}
            className="hidden text-xs text-fg-secondary hover:text-foreground min-[1180px]:inline-flex"
          >
            {railHidden ? 'Show context' : 'Hide context'}
          </Button>
          <Button
            type="button"
            size="icon-sm"
            variant="ghost"
            aria-label="Copy link"
            title="Copy link"
            className="size-8 text-fg-secondary hover:bg-layer-2 hover:text-foreground"
            onClick={copyLink}
          >
            {copied ? <Check className="size-3.5 text-success" /> : <Link2 className="size-3.5" />}
          </Button>
        </div>
      </header>

      {/* Main Reading Stage + Optional Collapsible Context Rail */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          <ReadingContextSlot.Provider value={inlineContext}>
            <Screen item={item} />
          </ReadingContextSlot.Provider>
        </div>
        {!railHidden && <ContextRail item={item} now={now} />}
      </div>
    </div>
  )
}

export const PeekPane = ReadingView
