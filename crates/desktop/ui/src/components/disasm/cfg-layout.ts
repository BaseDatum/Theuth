// The Graph tab's geometry: one box per basic block (its instructions as monospace lines), laid out top → bottom by
// the app's ELK worker (`lib/diagram/elk`), with a plain layered stand-in when ELK fails or times out.

import type { ElkNode } from 'elkjs/lib/elk-api.js'
import { ELK_OPTIONS, fnv, type Layout } from '@/lib/diagram/elk'
import type { Cfg, CfgBlock } from './api'

export const BLOCK_PX = 12
export const BLOCK_LINE = 16
export const BLOCK_HEAD = 22
export const BLOCK_PAD = 8
/** Longest instruction text drawn before an ellipsis. */
export const BLOCK_COLS = 56
/** Instructions drawn per block before `… N more`. */
export const BLOCK_ROWS = 40

const CHAR_PX = BLOCK_PX * 0.6

/** The lines a block box draws: `addr  text`, capped at `BLOCK_ROWS` (+ a `… N more` line). */
export function blockLines(b: CfgBlock): string[] {
  const rows = b.rows ?? []
  const shown = rows.slice(0, BLOCK_ROWS).map((r) => {
    const t = `${r.text}${r.note ? `  ; ${r.note}` : ''}`
    return t.length > BLOCK_COLS ? `${t.slice(0, BLOCK_COLS - 1)}…` : t
  })
  if (rows.length > BLOCK_ROWS) shown.push(`… ${rows.length - BLOCK_ROWS} more`)
  if (!rows.length) shown.push(`${b.insns} instructions`)
  return shown
}

export function blockSize(b: CfgBlock): { w: number; h: number } {
  const lines = blockLines(b)
  const cols = Math.max(14, ...lines.map((l) => l.length + 10))
  return { w: Math.ceil(cols * CHAR_PX + 2 * BLOCK_PAD), h: BLOCK_HEAD + lines.length * BLOCK_LINE + BLOCK_PAD }
}

/** Structural identity of a graph (the ELK cache key). */
export function cfgHash(g: Cfg): string {
  const sizes = g.blocks.map((b) => `${b.id}:${b.start}:${blockSize(b).w}x${blockSize(b).h}`).join(',')
  const edges = g.edges.map((e) => `${e.from}>${e.to}`).join(',')
  return `cfg:${g.blocks.length}:${fnv(`${g.start}|${sizes}|${edges}`)}`
}

/** Edges ELK can take: both ends are blocks and they differ (ELK's import rejects a dangling end; a self-loop is drawn
 * by the view as an arc beside its block). */
export const drawable = (g: Cfg) => {
  const ids = new Set(g.blocks.map((b) => b.id))
  return g.edges.map((e, i) => ({ e, i })).filter(({ e }) => e.from !== e.to && ids.has(e.from) && ids.has(e.to))
}

export function toElk(g: Cfg): ElkNode {
  return {
    id: 'root',
    layoutOptions: {
      ...ELK_OPTIONS,
      'elk.direction': 'DOWN',
      'elk.spacing.nodeNode': '28',
      'elk.layered.spacing.nodeNodeBetweenLayers': '44',
      'elk.layered.spacing.edgeNodeBetweenLayers': '16',
      'elk.layered.nodePlacement.strategy': 'BRANDES_KOEPF',
    },
    children: g.blocks.map((b) => {
      const s = blockSize(b)
      return { id: `n:${b.id}`, width: s.w, height: s.h }
    }),
    edges: drawable(g).map(({ e, i }) => ({ id: `e:${i}`, sources: [`n:${e.from}`], targets: [`n:${e.to}`] })),
  }
}

const GAP_X = 32
const GAP_Y = 48

/**
 * The stand-in: layers by longest path from block 0 over forward edges (a back edge, to a block already on the
 * current path, does not push its target down), blocks of one layer side by side, straight edges. Every block gets a
 * place, unreachable ones in a last layer.
 */
export function layeredLayout(g: Cfg): Layout {
  const out = new Map<number, number[]>()
  for (const { e } of drawable(g)) out.set(e.from, [...(out.get(e.from) ?? []), e.to])
  const layer = new Map<number, number>()
  const onPath = new Set<number>()
  const visit = (id: number, depth: number) => {
    if ((layer.get(id) ?? -1) >= depth || onPath.has(id)) return
    layer.set(id, depth)
    onPath.add(id)
    for (const t of out.get(id) ?? []) if (!onPath.has(t)) visit(t, depth + 1)
    onPath.delete(id)
  }
  if (g.blocks.length) visit(g.blocks[0]!.id, 0)
  const last = Math.max(-1, ...layer.values()) + 1
  for (const b of g.blocks) if (!layer.has(b.id)) layer.set(b.id, last)
  const rows = new Map<number, CfgBlock[]>()
  for (const b of g.blocks) rows.set(layer.get(b.id)!, [...(rows.get(layer.get(b.id)!) ?? []), b])
  const sizes = new Map(g.blocks.map((b) => [b.id, blockSize(b)]))
  const widths = [...rows.entries()].map(([, bs]) => bs.reduce((w, b) => w + sizes.get(b.id)!.w, 0) + GAP_X * (bs.length - 1))
  const width = Math.max(0, ...widths)
  const nodes: Layout['nodes'] = []
  let y = 0
  for (const l of [...rows.keys()].sort((a, b) => a - b)) {
    const bs = rows.get(l)!
    const rowW = bs.reduce((w, b) => w + sizes.get(b.id)!.w, 0) + GAP_X * (bs.length - 1)
    let x = (width - rowW) / 2
    let h = 0
    for (const b of bs) {
      const s = sizes.get(b.id)!
      nodes.push({ id: String(b.id), x, y, w: s.w, h: s.h })
      x += s.w + GAP_X
      h = Math.max(h, s.h)
    }
    y += h + GAP_Y
  }
  const at = new Map(nodes.map((n) => [n.id, n]))
  const edges: Layout['edges'] = drawable(g).map(({ e, i }) => {
    const a = at.get(String(e.from))!
    const b = at.get(String(e.to))!
    return { index: i, sections: [{ start: { x: a.x + a.w / 2, y: a.y + a.h }, bends: [], end: { x: b.x + b.w / 2, y: b.y } }] }
  })
  return { nodes, edges, groups: [], width, height: Math.max(0, y - GAP_Y) }
}
