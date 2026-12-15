// The item graph as pure data: which arrows there are, how thick, and where every box sits. No React, no DOM.
// Items that nothing waits on and that wait on nothing (among the open items shown) sit on a grid; the rest are laid
// out in layers, longest path first, blockers on the left. Everything is ordered by (Upkeep last, name, id) and never by
// input order, so the same items always draw the same picture; a blocker cycle is broken at a back edge (DFS in that
// order), drawn backwards and flagged, never fatal.
import type { Item, ItemCounts } from '@/rpc/bindings/method.tasks.output'

export const ITEM_W = 232
export const ITEM_H = 112
const PAD = 24
const GAP_X = 96
const GAP_Y = 40
/** A lane: the thin row an arrow that skips a layer takes in the layers it crosses, and the gap around it. */
const LANE_H = 12
const LANE_GAP = 22
const GRID_GAP = 16
/** Space between the layered drawing and the grid under it, and the heading the grid carries. */
const GRID_SECTION_GAP = 32
const GRID_HEADING_H = 28
const EDGE_MIN = 1.5
const EDGE_MAX = 8

/** An arrow: `from` is the item with the blocker (the arrow starts there), `to` the item whose task waits on it. */
export type ItemEdge = { from: string; to: string; count: number }
/** `layer` is null on the grid. */
export type PlacedBox = { id: string; x: number; y: number; layer: number | null }
/** `back`: this arrow closes a cycle, so it runs against the layers. */
export type PlacedEdge = ItemEdge & { width: number; path: string; label: { x: number; y: number }; back: boolean }
/** `gridTop`: y of the grid's heading, null when there is no layered part above it (or no grid). */
export type ItemLayout = { boxes: PlacedBox[]; edges: PlacedEdge[]; width: number; height: number; gridTop: number | null }

/** Stroke width of an arrow from the number of blocker links it stands for: monotonic, clamped both ways. */
export const edgeWidth = (count: number): number => Math.min(EDGE_MAX, EDGE_MIN + 0.6 * Math.max(1, count))

/** Height of the count pill on an arrow, and the narrowest it gets (one digit). */
export const PILL_H = 20
const PILL_MIN_W = 22
const PILL_DIGIT_W = 7.5
const PILL_PAD = 12

/** Width of the pill that carries `text` (an arrow's count, 12 px semibold) in the layout's own units: grows with the digits, never below the one-digit pill. */
export const pillWidth = (text: string): number => Math.max(PILL_MIN_W, Math.round(text.length * PILL_DIGIT_W + PILL_PAD))

/** Done over every task that can still be done (cancelled ones are not part of the item's work). */
export function progress(c: ItemCounts): { done: number; total: number; pct: number } {
  const total = c.done + c.doing + c.review + c.blocked + c.todo + c.backlog
  return { done: c.done, total, pct: total === 0 ? 0 : (100 * c.done) / total }
}

const before = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0)
const order = (a: Item, b: Item) => Number(a.is_upkeep) - Number(b.is_upkeep) || before(a.name, b.name) || before(a.id, b.id)

/** The arrows among `items`, blocker → waiting item: from each item's `depends_on` (falling back to `cross_item_edges`
 * for older engines), one per pair at the largest count reported; edges to an item not in `items`, to itself, or with no links are dropped. */
export function itemEdges(items: readonly Item[]): ItemEdge[] {
  const rank = new Map([...items].sort(order).map((it, i) => [it.id, i]))
  const byPair = new Map<string, ItemEdge>()
  const add = (blocker: string, waiting: string, count: number) => {
    if (count <= 0 || blocker === waiting || !rank.has(blocker) || !rank.has(waiting)) return
    const key = `${blocker}\n${waiting}`
    const seen = byPair.get(key)
    if (!seen || count > seen.count) byPair.set(key, { from: blocker, to: waiting, count })
  }
  for (const it of items) {
    if (it.depends_on.length > 0) {
      for (const d of it.depends_on) add(d.item, it.id, d.count)
    } else {
      for (const e of it.cross_item_edges) add(e.to, e.from, e.count)
    }
  }
  return [...byPair.values()].sort((a, b) => rank.get(a.from)! - rank.get(b.from)! || rank.get(a.to)! - rank.get(b.to)!)
}

const r1 = (n: number) => Math.round(n * 10) / 10

export function layoutItems(items: readonly Item[], width: number): ItemLayout {
  const sorted = [...items].sort(order)
  const rank = new Map(sorted.map((it, i) => [it.id, i]))
  const edges = itemEdges(items)
  const linked = new Set(edges.flatMap((e) => [e.from, e.to]))
  const layered = sorted.filter((it) => linked.has(it.id)).map((it) => it.id)
  const loose = sorted.filter((it) => !linked.has(it.id)).map((it) => it.id)

  // Break cycles: a DFS in rank order; an arrow into a node still on the stack closes a cycle.
  const out = new Map<string, string[]>(layered.map((id) => [id, []]))
  for (const e of edges) out.get(e.from)!.push(e.to)
  const state = new Map<string, 1 | 2>()
  const back = new Set<string>()
  const visit = (n: string) => {
    state.set(n, 1)
    for (const h of out.get(n)!) {
      if (state.get(h) === 1) back.add(`${n}\n${h}`)
      else if (!state.has(h)) visit(h)
    }
    state.set(n, 2)
  }
  for (const n of layered) if (!state.has(n)) visit(n)

  // Longest-path layers over the arrows that remain.
  const preds = new Map<string, string[]>(layered.map((id) => [id, []]))
  for (const e of edges) if (!back.has(`${e.from}\n${e.to}`)) preds.get(e.to)!.push(e.from)
  const layerOf = new Map<string, number>()
  const depth = (n: string): number => {
    let d = layerOf.get(n)
    if (d === undefined) {
      d = preds.get(n)!.reduce((m, p) => Math.max(m, depth(p) + 1), 0)
      layerOf.set(n, d)
    }
    return d
  }
  for (const n of layered) depth(n)

  // An arrow that skips layers gets a lane in each layer it crosses: a thin placeholder row of its own, so it passes
  // between the boxes there instead of behind them. `chain` is the arrow's rows from its source to its target.
  const chains = new Map<string, string[]>()
  const nodeLayer = new Map(layerOf)
  const parents = new Map<string, string[]>(layered.map((id) => [id, []]))
  for (const e of edges) {
    const key = `${e.from}\n${e.to}`
    if (back.has(key)) continue
    const chain = [e.from]
    for (let k = layerOf.get(e.from)! + 1; k < layerOf.get(e.to)!; k++) {
      const lane = `~${key}@${k}`
      nodeLayer.set(lane, k)
      parents.set(lane, [chain[chain.length - 1]!])
      chain.push(lane)
    }
    parents.get(e.to)!.push(chain[chain.length - 1]!)
    chains.set(key, [...chain, e.to])
  }

  // Order inside a layer: by the mean row of what it hangs from (a lane: the row before it), ties real items by rank, then lanes by key.
  const columns: string[][] = []
  for (const [n, k] of nodeLayer) (columns[k] ??= []).push(n)
  const row = new Map<string, number>()
  const tie = (a: string, b: string) => (rank.has(a) ? rank.get(a)! : Infinity) - (rank.has(b) ? rank.get(b)! : Infinity) || before(a, b)
  columns.forEach((col, k) => {
    const mean = (n: string) => {
      const ps = parents.get(n)!
      return ps.length === 0 ? 0 : ps.reduce((sum, p) => sum + row.get(p)!, 0) / ps.length
    }
    if (k > 0) col.sort((a, b) => mean(a) - mean(b) || tie(a, b))
    else col.sort(tie)
    col.forEach((n, i) => row.set(n, i))
  })

  const heightOf = (id: string) => (rank.has(id) ? ITEM_H : LANE_H)
  const gapAfter = (a: string, b: string) => (rank.has(a) && rank.has(b) ? GAP_Y : LANE_GAP)
  const columnH = (col: string[]) => col.reduce((h, n, i) => h + heightOf(n) + (i > 0 ? gapAfter(col[i - 1]!, n) : 0), 0)
  const maxH = Math.max(0, ...columns.map(columnH))
  const boxes: PlacedBox[] = []
  const at = new Map<string, PlacedBox>()
  const laneY = new Map<string, number>()
  columns.forEach((col, k) => {
    let y = PAD + (maxH - columnH(col)) / 2
    col.forEach((id, i) => {
      if (i > 0) y += gapAfter(col[i - 1]!, id)
      const x = PAD + k * (ITEM_W + GAP_X)
      if (rank.has(id)) {
        const b = { id, x, y, layer: k }
        boxes.push(b)
        at.set(id, b)
      } else laneY.set(id, y + LANE_H / 2)
      y += heightOf(id)
    })
  })
  let w = columns.length === 0 ? 0 : 2 * PAD + columns.length * ITEM_W + (columns.length - 1) * GAP_X
  let bottom = columns.length === 0 ? 0 : PAD + maxH + PAD

  let gridTop: number | null = null
  if (loose.length > 0) {
    const cols = Math.max(1, Math.floor((width - 2 * PAD + GRID_GAP) / (ITEM_W + GRID_GAP)))
    let top = PAD
    if (columns.length > 0) {
      gridTop = bottom - PAD + GRID_SECTION_GAP
      top = gridTop + GRID_HEADING_H
    }
    loose.forEach((id, i) => boxes.push({ id, x: PAD + (i % cols) * (ITEM_W + GRID_GAP), y: top + Math.floor(i / cols) * (ITEM_H + GRID_GAP), layer: null }))
    const used = Math.min(cols, loose.length)
    w = Math.max(w, 2 * PAD + used * ITEM_W + (used - 1) * GRID_GAP)
    bottom = top + Math.ceil(loose.length / cols) * (ITEM_H + GRID_GAP) - GRID_GAP + PAD
  }

  // Where an arrow leaves and enters a box: spread along its side in the order of what is on the other end, so arrows
  // converging on one item arrive apart.
  const farY = (key: string, end: 'first' | 'last') => {
    const chain = chains.get(key)!
    const other = end === 'first' ? chain[1]! : chain[chain.length - 2]!
    return laneY.get(other) ?? at.get(other)!.y + ITEM_H / 2
  }
  const port = new Map<string, number>()
  for (const b of boxes) {
    const ins = edges.filter((e) => e.to === b.id && chains.has(`${e.from}\n${e.to}`)).map((e) => `${e.from}\n${e.to}`)
    const outs = edges.filter((e) => e.from === b.id && chains.has(`${e.from}\n${e.to}`)).map((e) => `${e.from}\n${e.to}`)
    ins.sort((x, y) => farY(x, 'last') - farY(y, 'last')).forEach((key, i) => port.set(`${key}\nin`, b.y + (ITEM_H * (i + 1)) / (ins.length + 1)))
    outs.sort((x, y) => farY(x, 'first') - farY(y, 'first')).forEach((key, i) => port.set(`${key}\nout`, b.y + (ITEM_H * (i + 1)) / (outs.length + 1)))
  }

  const placed = edges.map((e): PlacedEdge => {
    const key = `${e.from}\n${e.to}`
    const a = at.get(e.from)!
    const b = at.get(e.to)!
    const x1 = a.x + ITEM_W
    const x2 = b.x
    const isBack = back.has(key)
    const base = { ...e, width: edgeWidth(e.count), back: isBack }
    if (isBack) {
      const y1 = a.y + ITEM_H / 2
      const y2 = b.y + ITEM_H / 2
      const k = Math.abs(x2 - x1) / 2 + 60
      return {
        ...base,
        path: `M${r1(x1)} ${r1(y1)} C${r1(x1 + k)} ${r1(y1)} ${r1(x2 - k)} ${r1(y2)} ${r1(x2)} ${r1(y2)}`,
        label: { x: r1((x1 + x2) / 2), y: r1((y1 + y2) / 2) },
      }
    }
    // Points the arrow passes: out of the source, a run across each lane's column, into the target.
    const chain = chains.get(key)!
    const pts: [number, number][] = [[x1, port.get(`${key}\nout`)!]]
    for (const lane of chain.slice(1, -1)) {
      const left = PAD + nodeLayer.get(lane)! * (ITEM_W + GAP_X)
      pts.push([left, laneY.get(lane)!], [left + ITEM_W, laneY.get(lane)!])
    }
    pts.push([x2, port.get(`${key}\nin`)!])
    let path = `M${r1(pts[0]![0])} ${r1(pts[0]![1])}`
    for (let i = 1; i < pts.length; i++) {
      const [xa, ya] = pts[i - 1]!
      const [xb, yb] = pts[i]!
      path += ya === yb && xb - xa === ITEM_W ? ` L${r1(xb)} ${r1(yb)}` : ` C${r1((xa + xb) / 2)} ${r1(ya)} ${r1((xa + xb) / 2)} ${r1(yb)} ${r1(xb)} ${r1(yb)}`
    }
    const [xa, ya] = pts[pts.length - 2]!
    const [xb, yb] = pts[pts.length - 1]!
    return { ...base, path, label: { x: r1((xa + xb) / 2), y: r1((ya + yb) / 2) } }
  })
  return { boxes, edges: placed, width: w, height: bottom, gridTop }
}
