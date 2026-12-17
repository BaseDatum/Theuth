// The Graph tab: the CFG of the function under the cursor, blocks as boxes of instructions, edges coloured by kind
// (taken / not taken / jump / fallthrough), laid out by the app's ELK worker with the layered stand-in on failure.

import { Minus, Plus, Scan } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { Button } from '@/components/ui/button'
import { elkLayout, elkPeek, flattenElk, type Layout } from '@/lib/diagram/elk'
import { cn } from '@/lib/utils'
import { big, type Cfg, type CfgEdge, type DisasmRow } from './api'
import { BLOCK_HEAD, BLOCK_LINE, BLOCK_PAD, BLOCK_PX, BLOCK_ROWS, blockLines, cfgHash, layeredLayout, toElk } from './cfg-layout'
import { flowTone } from './tone'

const EDGE: Record<CfgEdge['kind'], string> = {
  taken: 'var(--color-success)',
  not_taken: 'var(--color-danger)',
  jump: 'var(--color-info)',
  fallthrough: 'var(--color-fg-tertiary)',
}
const PAD = 24

/** The layout of `g`: ELK's when it answers, the layered stand-in at once and on any failure. */
function useCfgLayout(g: Cfg): { layout: Layout; elk: boolean } {
  const hash = cfgHash(g)
  const [drawn, setDrawn] = useState<{ hash: string; layout: Layout; elk: boolean }>(() => {
    const hit = elkPeek<Layout>(hash)
    return hit ? { hash, layout: hit, elk: true } : { hash, layout: layeredLayout(g), elk: false }
  })
  useEffect(() => {
    let live = true
    if (typeof Worker === 'undefined') return
    elkLayout(hash, () => toElk(g), flattenElk).then(
      (layout) => live && setDrawn({ hash, layout, elk: true }),
      (e) => console.warn('cfg: layout failed; drawing the layered stand-in', e),
    )
    return () => {
      live = false
    }
    // `hash` is the graph's identity.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [hash])
  return drawn.hash === hash ? drawn : { layout: layeredLayout(g), elk: false }
}

export function GraphPane({
  g,
  selected,
  onSelect,
  onOpen,
  onFollow,
}: {
  g: Cfg
  /** The selected instruction's address. */
  selected: string | null
  onSelect(addr: string): void
  /** Show `addr` in the listing. */
  onOpen(addr: string): void
  onFollow(row: DisasmRow): void
}) {
  const { layout } = useCfgLayout(g)
  const [scale, setScale] = useState(1)
  const box = useRef<HTMLDivElement>(null)
  const pos = useMemo(() => new Map(layout.nodes.map((n) => [n.id, n])), [layout])
  const width = layout.width + 2 * PAD
  const height = layout.height + 2 * PAD
  const fit = () => {
    const el = box.current
    if (!el || !width || !height) return
    setScale(Math.max(0.2, Math.min(1, (el.clientWidth - 8) / width, (el.clientHeight - 8) / height)))
  }
  // Ctrl/⌘ + wheel (and a trackpad pinch, which arrives as ctrl+wheel) zooms; plain wheel scrolls.
  useEffect(() => {
    const el = box.current
    if (!el) return
    const wheel = (e: WheelEvent) => {
      if (!e.ctrlKey && !e.metaKey) return
      e.preventDefault()
      setScale((s) => Math.max(0.2, Math.min(2.5, s * (e.deltaY < 0 ? 1.1 : 1 / 1.1))))
    }
    el.addEventListener('wheel', wheel, { passive: false })
    return () => el.removeEventListener('wheel', wheel)
  }, [])
  const selfLoops = g.edges.filter((e) => e.from === e.to)
  return (
    <div className="relative flex min-h-0 flex-1 flex-col" data-disasm-graph="">
      <div className="absolute top-2 right-3 z-10 flex items-center gap-0.5 rounded-lg border border-border-subtle bg-layer-1/90 p-0.5 shadow-sm">
        <Button variant="ghost" size="icon-xs" aria-label="Zoom out" onClick={() => setScale((s) => Math.max(0.2, s / 1.25))}>
          <Minus />
        </Button>
        <span className="w-10 text-center text-[11px] tabular-nums text-fg-secondary">{Math.round(scale * 100)}%</span>
        <Button variant="ghost" size="icon-xs" aria-label="Zoom in" onClick={() => setScale((s) => Math.min(2.5, s * 1.25))}>
          <Plus />
        </Button>
        <Button variant="ghost" size="icon-xs" aria-label="Fit graph" onClick={fit}>
          <Scan />
        </Button>
      </div>
      <div ref={box} className="min-h-0 flex-1 overflow-auto bg-background">
        <div style={{ width: width * scale, height: height * scale }} className="relative">
          <div className="absolute top-0 left-0 origin-top-left" style={{ width, height, transform: `scale(${scale})` }}>
            <svg width={width} height={height} className="absolute inset-0" aria-hidden>
              <defs>
                {Object.entries(EDGE).map(([k, c]) => (
                  <marker key={k} id={`cfg-arrow-${k}`} viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
                    <path d="M0,0 L8,4 L0,8 z" fill={c} />
                  </marker>
                ))}
              </defs>
              {layout.edges.map((le) => {
                const e = g.edges[le.index]
                const s = le.sections[0]
                if (!e || !s) return null
                const pts = [s.start, ...s.bends, s.end].map((p) => `${p.x + PAD},${p.y + PAD}`).join(' ')
                const back = (big(g.blocks.find((b) => b.id === e.to)?.start) ?? 0n) <= (big(g.blocks.find((b) => b.id === e.from)?.start) ?? 0n)
                return (
                  <polyline
                    key={le.index}
                    points={pts}
                    fill="none"
                    stroke={EDGE[e.kind]}
                    strokeWidth={back ? 1.6 : 1.3}
                    strokeDasharray={e.kind === 'fallthrough' ? '4 3' : undefined}
                    markerEnd={`url(#cfg-arrow-${e.kind})`}
                    data-edge={e.kind}
                  />
                )
              })}
              {selfLoops.map((e, i) => {
                const n = pos.get(String(e.from))
                if (!n) return null
                const x = n.x + n.w + PAD
                const y1 = n.y + PAD + n.h * 0.3
                const y2 = n.y + PAD + n.h * 0.7
                return <path key={`self${i}`} d={`M${x},${y1} C${x + 28},${y1} ${x + 28},${y2} ${x + 2},${y2}`} fill="none" stroke={EDGE[e.kind]} strokeWidth={1.3} markerEnd={`url(#cfg-arrow-${e.kind})`} data-edge={e.kind} />
              })}
            </svg>
            {g.blocks.map((b) => {
              const n = pos.get(String(b.id))
              if (!n) return null
              const rows = b.rows ?? []
              const lines = blockLines(b)
              const entry = b.id === g.blocks[0]?.id
              return (
                <div
                  key={b.id}
                  data-block={b.id}
                  className={cn('absolute overflow-hidden rounded-md border bg-layer-1 font-mono shadow-sm', entry ? 'border-fg-accent' : 'border-border-strong')}
                  style={{ left: n.x + PAD, top: n.y + PAD, width: n.w, height: n.h, fontSize: BLOCK_PX, lineHeight: `${BLOCK_LINE}px` }}
                >
                  <div className="flex items-center justify-between gap-2 border-b border-border-subtle bg-layer-2 px-2 text-[10px] text-fg-secondary" style={{ height: BLOCK_HEAD - 4, marginBottom: 4 }}>
                    <span>{entry && g.symbol ? `${g.symbol} ` : ''}{b.start}</span>
                    <span>{b.insns} insn</span>
                  </div>
                  {lines.map((text, i) => {
                    const r: DisasmRow | undefined = i < Math.min(rows.length, BLOCK_ROWS) ? rows[i] : undefined
                    const sel = r !== undefined && r.addr === selected
                    return (
                      <div
                        key={i}
                        className={cn('flex cursor-default gap-2 whitespace-pre', sel && 'bg-fg-accent/15', !r && 'text-fg-tertiary')}
                        style={{ paddingLeft: BLOCK_PAD, paddingRight: BLOCK_PAD }}
                        onClick={r ? () => onSelect(r.addr) : undefined}
                        onDoubleClick={r ? () => onOpen(r.addr) : undefined}
                      >
                        {r && <span className="text-fg-tertiary">{r.addr.slice(2).padStart(6, ' ')}</span>}
                        {r?.target ? (
                          <button type="button" className={cn('truncate text-left underline decoration-dotted underline-offset-2', flowTone(r.flow))} onClick={(ev) => (ev.stopPropagation(), onFollow(r))}>
                            {text}
                          </button>
                        ) : (
                          <span className={cn('truncate', r && flowTone(r.flow))}>{text}</span>
                        )}
                      </div>
                    )
                  })}
                </div>
              )
            })}
          </div>
        </div>
      </div>
      <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 border-t border-border-subtle px-3 py-1 text-[11px] text-fg-secondary">
        <span>
          {g.blocks.length} blocks · {g.edges.length} edges{g.bounded_by === 'heuristic' ? ' · bounds heuristic' : ''}
          {g.indirect_jumps ? ` · ${g.indirect_jumps} indirect jump${g.indirect_jumps > 1 ? 's' : ''} (successors unknown)` : ''}
        </span>
        {(Object.keys(EDGE) as CfgEdge['kind'][]).map((k) => (
          <span key={k} className="inline-flex items-center gap-1">
            <span className="inline-block h-0.5 w-3" style={{ background: EDGE[k] }} />
            {k.replace('_', ' ')}
          </span>
        ))}
      </div>
    </div>
  )
}
