import { Link } from '@tanstack/react-router'
import { Activity, TriangleAlert } from 'lucide-react'
import { type ReactElement, useEffect, useRef, useState } from 'react'
import { shortId } from '@/components/tasks/helpers'
import { Button } from '@/components/ui/button'
import { Popover, PopoverAnchor, PopoverContent } from '@/components/ui/popover'
import { ResponsivePopover } from '@/components/ui/responsive-popover'
import { useIsMobile } from '@/hooks/use-mobile'
import { cn } from '@/lib/utils'
import { type AgentHealth, anomalyCount, anomalyText, compact, counters, hhmm, quiet } from './health'

const OPEN_MS = 200
const CLOSE_MS = 120
const MAX_SESSIONS = 6
const MAX_STALE = 6
const QUIET = 'No activity in the last hour'
const link = 'font-mono text-primary underline decoration-fg-tertiary/50 underline-offset-2 hover:decoration-current focus-visible:decoration-current'

/** "<agent> health, last hour": the popover's accessible name. */
export const healthLabel = (agent: string): string => `${agent} health, last hour`

/** The small warning dot on a card (or beside a row's button) whose agent has an open anomaly. */
export function HealthDot({ n, className }: { n: number; className?: string }) {
  return <span role="img" aria-label={anomalyCount(n)} title={anomalyCount(n)} className={cn('size-2.5 rounded-full border-2 border-background bg-warning', className)} />
}

/**
 * One agent's last-hour counters, the rules the engine flagged, and when the numbers were taken. `capped` (the
 * popover) scrolls the body itself under the space Radix leaves the popover: `PopoverContent` must not carry the
 * overflow (the Liquid Glass backdrop rule), so this inner element does. The phone sheet already scrolls its body.
 */
export function HealthBody({ row, stamp, capped = true }: { row: AgentHealth; stamp: number; capped?: boolean }) {
  return (
    <div data-slot="health-body" className={cn('flex min-w-0 flex-col gap-2.5 text-xs', capped && 'max-h-[min(24rem,calc(var(--radix-popover-content-available-height)-1.5rem))] -mr-2 overflow-y-auto pr-2')}>
      <div className="flex min-w-0 items-baseline gap-2">
        <b className="min-w-0 truncate text-sm">{row.agent}</b>
        <span className="ml-auto shrink-0 text-fg-tertiary tabular-nums">last hour{stamp > 0 && ` · refreshed ${hhmm(stamp)}`}</span>
      </div>
      {row.anomalies.length > 0 && (
        <ul className="m-0 flex list-none flex-col gap-1 p-0">
          {row.anomalies.map((x) => (
            <li key={x.rule} className="flex items-center gap-1.5 rounded-md border border-warning-border bg-warning-bg px-2 py-1 font-medium text-warning tabular-nums">
              <TriangleAlert aria-hidden className="size-3.5 shrink-0" />
              {anomalyText(x)}
            </li>
          ))}
        </ul>
      )}
      {quiet(row) ? (
        <p className="m-0 text-[13px] text-fg-tertiary">{QUIET}</p>
      ) : (
        <>
          <dl className="m-0 grid grid-cols-[1fr_auto] gap-x-4 gap-y-1.5">
            {counters(row).map((c) => (
              <div key={c.rule} data-rule={c.rule} data-anomaly={c.anomaly ? '' : undefined} className="contents">
                <dt className="text-fg-secondary">{c.label}</dt>
                <dd className={cn('m-0 text-right font-medium tabular-nums', c.anomaly && 'text-warning')}>{c.rule === 'tokens' ? compact(c.value) : c.value}</dd>
              </div>
            ))}
          </dl>
          {row.stale_doing.length > 0 && (
            <p className="m-0 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-fg-tertiary">
              <span>stale doing:</span>
              {row.stale_doing.slice(0, MAX_STALE).map((t) => (
                <Link key={t} to="/tasks/$id" params={{ id: t }} title={t} className={link}>
                  {shortId(t)}
                </Link>
              ))}
              {row.stale_doing.length > MAX_STALE && <span>+{row.stale_doing.length - MAX_STALE} more</span>}
            </p>
          )}
          {row.sessions.length > 0 && (
            <p className="m-0 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-fg-tertiary">
              <span>sessions:</span>
              {row.sessions.slice(0, MAX_SESSIONS).map((s) => (
                <Link key={s} to="/c/$session" params={{ session: s }} title={s} className={link}>
                  {s.slice(0, 8)}…
                </Link>
              ))}
              {row.sessions.length > MAX_SESSIONS && <span>+{row.sessions.length - MAX_SESSIONS} more</span>}
            </p>
          )}
        </>
      )}
    </div>
  )
}

/**
 * Makes its one child (an agent's org-chart card) the anchor of a health popover: opens `OPEN_MS` after the mouse rests
 * on it (never with a button down, so panning the chart does not flash popovers) and at once on keyboard focus; closes
 * on leave, blur, Escape, a press, or a wheel step (the chart moves under the popover). The content is portaled, so the
 * chart's overflow and transform neither clip nor scale it. Without a row (theuth, another engine's agent, an engine
 * without `team_health`) the child is the same element with no behaviour.
 */
export function HealthHover({ row, stamp, children }: { row: AgentHealth | undefined; stamp: number; children: ReactElement }) {
  const [open, setOpen] = useState(false)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const content = useRef<HTMLDivElement>(null)
  const set = (to: boolean, ms = 0) => {
    clearTimeout(timer.current)
    if (ms === 0) setOpen(to)
    else timer.current = setTimeout(() => setOpen(to), ms)
  }
  useEffect(() => () => clearTimeout(timer.current), [])
  return (
    <Popover open={open && row !== undefined} onOpenChange={(o) => set(o)}>
      <PopoverAnchor
        asChild
        onPointerEnter={(e: React.PointerEvent) => {
          if (row && e.pointerType !== 'touch' && e.buttons === 0) set(true, OPEN_MS)
        }}
        onPointerLeave={() => set(false, CLOSE_MS)}
        onPointerDown={() => set(false)}
        onWheel={() => set(false)}
        onFocus={() => row && set(true)}
        onBlur={(e: React.FocusEvent) => {
          const to = e.relatedTarget as Node | null
          if (!e.currentTarget.contains(to) && !content.current?.contains(to)) set(false)
        }}
      >
        {children}
      </PopoverAnchor>
      {row && (
        <PopoverContent
          ref={content}
          aria-label={healthLabel(row.agent)}
          side="bottom"
          align="center"
          className="w-72 p-3"
          onOpenAutoFocus={(e) => e.preventDefault()}
          onCloseAutoFocus={(e) => e.preventDefault()}
          onPointerDown={(e) => e.stopPropagation()}
          onPointerEnter={() => clearTimeout(timer.current)}
          onPointerLeave={() => set(false, CLOSE_MS)}
          onWheel={(e) => e.stopPropagation()}
        >
          <HealthBody row={row} stamp={stamp} />
        </PopoverContent>
      )}
    </Popover>
  )
}

/**
 * A list row's way in: a small button that opens the same content on click or tap (a bottom sheet on a phone).
 * Nothing for an agent without a row. The click does not reach the row, which opens the agent.
 */
export function HealthButton({ row, stamp }: { row: AgentHealth | undefined; stamp: number }) {
  // The phone sheet scrolls its own body: the body does not cap itself there, so there is one scroller, not two.
  const phone = useIsMobile()
  if (!row) return null
  const flagged = row.anomalies.length
  return (
    <ResponsivePopover
      title={healthLabel(row.agent)}
      side="bottom"
      align="start"
      popoverClassName="w-72 p-3"
      sheetBodyClassName="px-4 pt-2 pb-4"
      trigger={
        <Button variant="ghost" size="icon-xs" aria-label={`Show ${row.agent} health`} onClick={(e) => e.stopPropagation()} className={cn('relative shrink-0 max-sm:size-8', flagged > 0 ? 'text-warning' : 'text-fg-tertiary')}>
          <Activity />
          {flagged > 0 && <HealthDot n={flagged} className="absolute top-0 right-0 size-2 border" />}
        </Button>
      }
    >
      <div onClick={(e) => e.stopPropagation()}>
        <HealthBody row={row} stamp={stamp} capped={!phone} />
      </div>
    </ResponsivePopover>
  )
}
