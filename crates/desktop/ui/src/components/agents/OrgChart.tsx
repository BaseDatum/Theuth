import { Link, useNavigate } from '@tanstack/react-router'
import { GitFork, Maximize2, Minus, Plus } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { ago } from '@/components/sidebar/AgentTree'
import { WatchDot } from '@/components/chat/ObservedBar'
import { THEUTH } from '@/components/tasks/helpers'
import { useTasks } from '@/components/tasks/queries'
import { isStream, streamColor, streamTaskLabel } from '@/lib/session-tree'
import { noSidebarSwipe } from '@/lib/sidebar-swipe'
import { cn } from '@/lib/utils'
import type { AgentInfo } from '@/store/ui-events'
import { HealthDot, HealthHover } from './HealthPopover'
import type { HealthIndex } from './health'
import { ActiveSwitch, ActivityChip, AgentAvatar, BudgetBar, OrgBadge, PausedChip, RemoteChip, statusDot } from './identity'
import { nodeOrg } from './org-groups'
import { CARD_STRIP_CAP, dotLabel, stateText } from './sessions'
import { CARD, type Node, type NodeInfo, layout } from './tree'
import { useAgentSessions, useLingering } from './useAgentSessions'

const PAD = 32

/**
 * Paperclip's OrgChart: cards on absolute coordinates from `layout`, elbow edges in an SVG layer underneath, one
 * `translate/scale` transform for pan (drag) and zoom (wheel, buttons). Fits the whole tree on first paint.
 */
export function OrgChart({ root, info, health }: { root: Node; info: (n: Node) => NodeInfo; health: HealthIndex }) {
  const box = useRef<HTMLDivElement>(null)
  const l = layout(root)
  const [view, setView] = useState({ x: PAD, y: PAD, k: 1 })
  const drag = useRef<{ x: number; y: number; vx: number; vy: number } | null>(null)

  const fit = () => {
    const el = box.current
    if (!el) return
    const k = Math.min(1, (el.clientWidth - 2 * PAD) / l.width, (el.clientHeight - 2 * PAD) / l.height)
    setView({ k: Math.max(0.2, k), x: (el.clientWidth - l.width * k) / 2, y: PAD })
  }
  // Fit once per tree shape; the user's pan/zoom survives data refreshes.
  const shape = l.cards.map((c) => c.node.key).join(',')
  useEffect(fit, [shape])

  const zoom = (f: number, cx?: number, cy?: number) =>
    setView((v) => {
      const k = Math.min(2, Math.max(0.2, v.k * f))
      const el = box.current
      const px = cx ?? (el?.clientWidth ?? 0) / 2
      const py = cy ?? (el?.clientHeight ?? 0) / 2
      return { k, x: px - ((px - v.x) * k) / v.k, y: py - ((py - v.y) * k) / v.k }
    })

  return (
    <div
      ref={box}
      data-pinch-zoom="exempt"
      {...noSidebarSwipe}
      className={cn('relative min-h-0 flex-1 overflow-hidden bg-layer-1/40 select-none', drag.current ? 'cursor-grabbing' : 'cursor-grab')}
      onWheel={(e) => {
        const r = e.currentTarget.getBoundingClientRect()
        if (e.ctrlKey || e.metaKey) zoom(e.deltaY < 0 ? 1.1 : 0.9, e.clientX - r.left, e.clientY - r.top)
        else setView((v) => ({ ...v, x: v.x - e.deltaX, y: v.y - e.deltaY }))
      }}
      onPointerDown={(e) => {
        if (e.button !== 0) return
        drag.current = { x: e.clientX, y: e.clientY, vx: view.x, vy: view.y }
        e.currentTarget.setPointerCapture(e.pointerId)
      }}
      onPointerMove={(e) => {
        const d = drag.current
        if (d) setView((v) => ({ ...v, x: d.vx + e.clientX - d.x, y: d.vy + e.clientY - d.y }))
      }}
      onPointerUp={() => {
        drag.current = null
      }}
    >
      <svg className="pointer-events-none absolute inset-0 size-full" aria-hidden>
        <g transform={`translate(${view.x} ${view.y}) scale(${view.k})`}>
          {l.edges.map(({ from, to }) => {
            const x1 = from.x + CARD.w / 2
            const y1 = from.y + CARD.h
            const x2 = to.x + CARD.w / 2
            const my = y1 + CARD.gy / 2
            return <path key={to.node.key} d={`M${x1} ${y1} L${x1} ${my} L${x2} ${my} L${x2} ${to.y}`} fill="none" className="stroke-border" strokeWidth={1.5} />
          })}
        </g>
      </svg>
      <div className="absolute top-0 left-0" style={{ transform: `translate(${view.x}px, ${view.y}px) scale(${view.k})`, transformOrigin: '0 0' }}>
        {l.cards.map((p) => (
          <AgentCard key={p.node.key} node={p.node} info={info(p.node)} health={health} style={{ left: p.x, top: p.y, width: CARD.w, minHeight: CARD.h }} />
        ))}
      </div>
      <div className="absolute top-2 right-2 flex flex-col gap-1 rounded-lg border border-border-subtle bg-background p-1">
        <Button variant="ghost" size="icon-xs" aria-label="Zoom in" onClick={() => zoom(1.25)}>
          <Plus />
        </Button>
        <Button variant="ghost" size="icon-xs" aria-label="Zoom out" onClick={() => zoom(0.8)}>
          <Minus />
        </Button>
        <Button variant="ghost" size="icon-xs" aria-label="Fit to screen" onClick={fit}>
          <Maximize2 />
        </Button>
      </div>
    </div>
  )
}

/** One agent: the card body links to the detail page; under it the live-sessions strip (100 D4) — a sibling, so a dot tap opens the session, not the agent. */
export function AgentCard({
  node,
  info,
  health,
  style,
  className,
}: {
  node: Node
  info: NodeInfo
  health: HealthIndex
  style?: React.CSSProperties
  className?: string
}) {
  const { name, agent: a, remote: r, on } = node
  const title = a?.file.title ?? r?.title ?? name
  const org = nodeOrg(node)
  const positioned = style !== undefined
  // 182: another machine's agent — no page, desk or switch here; the file's status, dimmed.
  if (r)
    return (
      <div
        draggable={false}
        onPointerDown={(e) => e.stopPropagation()}
        className={cn(
          positioned ? 'absolute' : 'relative min-h-[112px]',
          'flex flex-col gap-1.5 rounded-lg border border-dashed border-border-subtle bg-background p-2.5 text-sm opacity-[.72]',
          className,
        )}
        style={style}
      >
        <div className="flex items-center gap-2">
          <AgentAvatar name={name} title={title} size={32} />
          <span className="min-w-0 flex-1">
            <span className="block truncate font-semibold leading-tight">
              {title}
              {on && <span className="font-normal text-fg-tertiary"> — on {on}</span>}
            </span>
            <span className="block truncate font-mono text-[11px] text-fg-tertiary">{info.where}</span>
          </span>
        </div>
        <div className="flex items-center gap-1.5 text-xs text-fg-secondary">
          <RemoteChip status={r.status} />
          <OrgBadge org={org} />
          <span className="ml-auto shrink-0 tabular-nums">{info.open ?? '—'} open</span>
        </div>
      </div>
    )
  const row = a ? health.byAgent.get(name) : undefined
  return (
    <HealthHover row={row} stamp={health.stamp}>
      <div
        draggable={false}
        onPointerDown={(e) => e.stopPropagation()}
        className={cn(
          positioned ? 'absolute' : 'relative min-h-[112px]',
          'flex flex-col gap-1.5 rounded-lg border border-border-subtle bg-background p-2.5 text-sm shadow-xs hover:bg-layer-2',
          a?.file.paused && 'opacity-60',
          className,
        )}
        style={style}
      >
        <Link to="/agents/$name/$tab" params={{ name, tab: 'overview' }} draggable={false} className="flex flex-col gap-1.5">
          <div className="flex items-center gap-2">
            <span className="relative shrink-0">
              <AgentAvatar name={name} title={title} size={32} />
              <span className={cn('absolute -right-0.5 -bottom-0.5 size-2.5 rounded-full border-2 border-background', a ? statusDot(a.status) : 'bg-success')} aria-hidden />
            </span>
            <span className="min-w-0 flex-1">
              <span className="block truncate font-semibold leading-tight">
                {title}
                {on && <span className="font-normal text-fg-tertiary"> — on {on}</span>}
              </span>
              <span className="block truncate font-mono text-[11px] text-fg-tertiary">{info.where}</span>
            </span>
            {name === THEUTH ? <Badge variant="outline">built-in</Badge> : a && <ActiveSwitch agent={a} withLabel={false} />}
          </div>
          <div className="flex items-center gap-1.5 text-xs text-fg-secondary">
            {a && (a.status === 'paused' ? <PausedChip agent={a} /> : a.file.paused ? <span className="text-fg-tertiary">paused</span> : <ActivityChip status={a.status} waiting={a.waiting_on} />)}
            <OrgBadge org={org} />
            {a && <span className="ml-auto shrink-0 tabular-nums">{info.open ?? a.open_tasks} open</span>}
          </div>
          {a && <BudgetBar agent={a} />}
        </Link>
        <CardStrip desk={a?.desk ?? null} />
        {row && row.anomalies.length > 0 && <HealthDot n={row.anomalies.length} className="absolute -top-1 -left-1" />}
      </div>
    </HealthHover>
  )
}

/** 238: summary label on an org-chart card's live strip. */
export function stripSummary(desk: string | null, live: readonly AgentInfo[]): string {
  if (desk === null) return 'no desk'
  const streams = live.filter(isStream).length
  if (streams > 0) {
    const s = `${streams} stream${streams === 1 ? '' : 's'}`
    return live.length > streams ? `${s} · ${live.length} live` : s
  }
  return live.length > 0 ? `${live.length} live` : 'idle'
}

/**
 * The desk dot (pulsing while the desk's own turn runs), one blinking dot per live descendant in spawn order
 * (`CARD_STRIP_CAP`, then `+N`), and the count. Always rendered so every card keeps `CARD.h`.
 */
function CardStrip({ desk }: { desk: string | null }) {
  const { rows, live, deskRunning } = useAgentSessions(desk)
  const { data: tasks } = useTasks()
  const lingering = useLingering(useMemo(() => live.map((r) => r.id), [live]))
  const shown = lingering.ids.map((id) => rows[id]).filter((r): r is AgentInfo => r !== undefined)
  return (
    <div className="flex h-5 items-center gap-1.5 text-[11px] text-fg-tertiary">
      <span
        className={cn('size-2 shrink-0 rounded-full', deskRunning ? 'bg-success animate-pulse' : 'bg-fg-tertiary/40')}
        title={desk === null ? 'no desk' : `desk · ${deskRunning ? 'running' : 'idle'}`}
      />
      {shown.slice(0, CARD_STRIP_CAP).map((row) => (
        <StripDot key={row.id} row={row} leaving={row.id in lingering.leaving} taskLabel={isStream(row) ? streamTaskLabel(row.id, tasks) : undefined} />
      ))}
      {shown.length > CARD_STRIP_CAP && <span className="tabular-nums">+{shown.length - CARD_STRIP_CAP}</span>}
      <span className="ml-auto truncate tabular-nums">{stripSummary(desk, live)}</span>
    </div>
  )
}

/**
 * `SubagentDot`'s shape as a button (the strip is outside the card's link): the circle re-keyed per beat restarts
 * `subagent-blink`; a watch-only child (141 §9.2c, R4) is the same `WatchDot` and `watching` title as the composer strip.
 * A parallel stream (238) renders a mineral-tinted fork pill (`s1`, `s2`, …) with its checked-out task in the tooltip.
 */
export function StripDot({ row, leaving, taskLabel }: { row: AgentInfo; leaving: boolean; taskLabel?: string }) {
  const navigate = useNavigate()
  const observed = row.observed ?? undefined
  const stream = isStream(row)
  const accent = stream ? streamColor(row.name) : undefined
  const label = stream
    ? [`stream ${row.name}`, taskLabel, stateText(row.state)].filter(Boolean).join(' · ')
    : `${dotLabel(row)} · ${ago(row.activity?.last_active ?? row.started_at ?? row.finished_at)}`
  return (
    <button
      type="button"
      onPointerDown={(e) => e.stopPropagation()}
      onClick={() => void navigate({ to: '/c/$session', params: { session: row.id } })}
      className={cn(
        'subagent-dot-in flex shrink-0 items-center justify-center',
        stream ? 'h-5' : 'size-5',
        leaving && 'opacity-0 transition-opacity duration-700',
      )}
      title={label}
      aria-label={label}
    >
      {observed ? (
        <WatchDot state={observed.state} beat={row.beat} />
      ) : stream ? (
        <span
          key={row.beat ?? 0}
          data-stream-dot={row.name}
          className={cn(
            'inline-flex h-4 items-center gap-0.5 rounded-full border px-1 font-mono text-[10px] leading-none font-semibold',
            row.beat !== undefined && 'subagent-blink',
          )}
          style={{
            color: accent,
            backgroundColor: `color-mix(in oklab, ${accent} 16%, transparent)`,
            borderColor: `color-mix(in oklab, ${accent} 38%, transparent)`,
          }}
        >
          <GitFork aria-hidden className="size-2.5 shrink-0" />
          <span>{row.name}</span>
        </span>
      ) : (
        <span
          key={row.beat ?? 0}
          className={cn('subagent-dot size-2 rounded-full', row.state.state === 'approval' ? 'bg-warning' : 'bg-success', row.beat !== undefined && 'subagent-blink')}
        />
      )}
    </button>
  )
}
