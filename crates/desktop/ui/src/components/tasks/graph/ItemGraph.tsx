// The task graph's first level: one box per open item, an arrow from the item that holds a blocker to the item whose
// task waits on it (the number on it is how many such waits). Boxes are real buttons, so Tab/Enter drill in; the
// layout is `item-layout.ts`, the status word and colour are the engine's (`items/item-status.ts`), never worked out here.
import { useEffect, useId, useRef, useState } from 'react'
import type { Item } from '@/rpc/bindings/method.tasks.output'
import { ITEM_STATUS, tint } from '../items/item-status'
import { ITEM_H, ITEM_W, layoutItems, PILL_H, pillWidth, progress } from './item-layout'

const plural = (n: number, one: string, many = `${one}s`) => `${n} ${n === 1 ? one : many}`

/** The pane's width, for the grid's column count; 960 until measured (and where nothing can be measured). */
function useWidth(ref: React.RefObject<HTMLElement | null>): number {
  const [w, setW] = useState(960)
  useEffect(() => {
    const el = ref.current
    if (!el) return
    const measure = () => el.clientWidth > 0 && setW(el.clientWidth)
    measure()
    const ro = new ResizeObserver(measure)
    ro.observe(el)
    return () => ro.disconnect()
  }, [ref])
  return w
}

export function ItemGraph({ items, onOpen }: { items: readonly Item[]; onOpen(id: string): void }) {
  const pane = useRef<HTMLDivElement>(null)
  const width = useWidth(pane)
  // One marker per mounted graph: `useId` gives `:r1:`, whose colons are not safe in `url(#…)` in every engine.
  const arrow = `item-arrow-${useId().replaceAll(':', '')}`
  if (items.length === 0)
    return (
      <div className="flex size-full flex-col items-center justify-center gap-1 p-6 text-center text-sm text-fg-tertiary">
        <p>No items yet.</p>
        <p>An item groups the tasks that deliver one outcome; the graph shows up once one exists.</p>
      </div>
    )
  const layout = layoutItems(items, width)
  const byId = new Map(items.map((i) => [i.id, i]))
  const at = new Map(layout.boxes.map((b) => [b.id, b]))
  return (
    <div className="flex size-full min-h-0 flex-col">
      <div ref={pane} className="min-h-0 flex-1 overflow-auto" role="group" aria-label="Items">
        <div className="relative" style={{ width: layout.width, height: layout.height }}>
          <svg className="pointer-events-none absolute inset-0" width={layout.width} height={layout.height} aria-hidden>
            <defs>
              <marker id={arrow} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="10" markerHeight="10" markerUnits="userSpaceOnUse" orient="auto">
                <path d="M0,0L10,5L0,10z" style={{ fill: 'var(--status-danger-fg)' }} />
              </marker>
            </defs>
            {layout.edges.map((e) => {
              const pillW = pillWidth(String(e.count))
              return (
                <g key={`${e.from}>${e.to}`}>
                  <title>{`${byId.get(e.to)?.name} waits on ${byId.get(e.from)?.name}: ${plural(e.count, 'task')}`}</title>
                  <path
                    data-edge={`${e.from}>${e.to}`}
                    d={e.path}
                    fill="none"
                    strokeWidth={e.width}
                    strokeDasharray="5 3"
                    opacity={0.75}
                    markerEnd={`url(#${arrow})`}
                    style={{ stroke: 'var(--status-danger-fg)' }}
                  />
                  <rect x={e.label.x - pillW / 2} y={e.label.y - PILL_H / 2} width={pillW} height={PILL_H} rx={PILL_H / 2} style={{ fill: 'var(--card)', stroke: 'var(--status-danger-fg)' }} strokeWidth={1} />
                  <text data-edge-label={`${e.from}>${e.to}`} x={e.label.x} y={e.label.y + 4} textAnchor="middle" fontSize={12} fontWeight={600} style={{ fill: 'var(--status-danger-fg)' }}>
                    {e.count}
                  </text>
                </g>
              )
            })}
          </svg>
          {layout.gridTop !== null && (
            <p className="absolute text-xs text-fg-tertiary" style={{ left: 24, top: layout.gridTop }}>
              Not linked to another item
            </p>
          )}
          {layout.boxes.map((b) => {
            const it = byId.get(b.id)!
            const st = ITEM_STATUS[it.status]
            const p = progress(it.counts)
            const you = it.waiting_on_you.length
            const blockedOn = layout.edges
              .filter((e) => e.to === it.id)
              .map((e) => `${plural(e.count, 'task')} in ${byId.get(e.from)!.name}`)
            const name = [
              ...(it.key ? [it.key] : []),
              it.name,
              st.label,
              plural(p.total, 'task'),
              ...(you > 0 ? [`${you} waiting on you`] : []),
              `${p.done} of ${p.total} done`,
              ...(blockedOn.length > 0 ? [`blocked on ${blockedOn.join(', ')}`] : []),
            ].join(', ')
            return (
              <button
                key={it.id}
                type="button"
                data-item={it.id}
                aria-label={name}
                onClick={() => onOpen(it.id)}
                className="absolute flex flex-col justify-between rounded-[10px] border border-border-subtle bg-card p-3 text-left text-card-foreground outline-none hover:bg-layer-2 focus-visible:ring-2 focus-visible:ring-ring"
                style={{ left: at.get(it.id)!.x, top: at.get(it.id)!.y, width: ITEM_W, height: ITEM_H }}
              >
                <span className="line-clamp-2 text-[13.5px] font-semibold leading-snug">
                  {it.key && (
                    <span data-slot="item-key" className="mr-1.5 font-mono text-[11px] font-medium text-fg-tertiary">
                      {it.key}
                    </span>
                  )}
                  {it.name}
                </span>
                <span className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-fg-secondary">
                  <span data-status={it.status} className="inline-flex items-center gap-1 rounded-full border px-1.5 py-px font-medium text-foreground" style={{ borderColor: tint(st.colour, 45), background: tint(st.colour, 12) }}>
                    <span aria-hidden className="size-2 rounded-full" style={{ background: st.colour }} />
                    {st.label}
                  </span>
                  <span>{plural(p.total, 'task')}</span>
                  {you > 0 && <span className="rounded-full border border-warning-border bg-warning-bg px-1.5 py-px text-[11px] font-semibold text-warning">{you} waiting on you</span>}
                </span>
                <span className="flex items-center gap-2 text-[11px] text-fg-secondary">
                  <span aria-hidden className="h-2 flex-1 overflow-hidden rounded bg-border-default">
                    <span data-progress className="block h-full" style={{ width: `${p.pct}%`, background: st.colour }} />
                  </span>
                  <span>
                    {p.done}/{p.total} done
                  </span>
                </span>
              </button>
            )
          })}
        </div>
      </div>
      <p className="shrink-0 border-t border-border-subtle px-3 py-1.5 text-xs text-fg-tertiary">
        An arrow means a task in one item waits on a task in another; the number is how many. Open an item to see its tasks.
      </p>
    </div>
  )
}
