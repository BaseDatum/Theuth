// Standalone ELK shim for `ui://theuth/json-render.html` (design 246 §5, §9 Q2).
// Replaces `@/lib/diagram/elk` via Vite alias in `vite.mcp-app.config.ts` so ELK runs in-thread using
// `elkjs/lib/elk.bundled.js` with zero external Web Worker script fetch under strict zero-egress CSP (`csp: {}`).

import ELK, { type ELK as ElkApi, type ElkExtendedEdge, type ElkNode } from 'elkjs/lib/elk.bundled.js'
import { diagramTokens } from '@/lib/diagram-theme'
import type { Point, Size } from '@/lib/diagram/types'

export interface LayoutNode extends Point, Size {
  id: string
}
export interface LayoutGroup extends Point, Size {
  id: string
}
export interface LayoutEdge {
  index: number
  sections: { start: Point; bends: Point[]; end: Point }[]
  label?: Point & Size
}
export interface Layout {
  nodes: LayoutNode[]
  edges: LayoutEdge[]
  groups: LayoutGroup[]
  width: number
  height: number
}

export const WRAP = 24
export const FONT_PX = 13
export const LINE_PX = 17
export const PAD_X = 12
export const PAD_Y = 8
export const MIN_SIZE: Size = { w: 64, h: 32 }
export const LAYOUT_TIMEOUT_MS = 2000

export const ELK_OPTIONS = {
  'elk.algorithm': 'layered',
  'elk.edgeRouting': 'ORTHOGONAL',
  'elk.layered.considerModelOrder.strategy': 'NODES_AND_EDGES',
  'elk.hierarchyHandling': 'INCLUDE_CHILDREN',
  'elk.spacing.nodeNode': '24',
  'elk.layered.spacing.nodeNodeBetweenLayers': '40',
  'elk.spacing.edgeLabel': '4',
}
export const GROUP_OPTIONS = { 'elk.padding': '[top=28,left=12,bottom=12,right=12]' }

export function norm(s: string | null | undefined): string {
  return (s ?? '').replace(/\s+/g, ' ').trim()
}

export function fnv(s: string): string {
  let h = 0x811c9dc5
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193)
  return (h >>> 0).toString(16).padStart(8, '0')
}

export function wrapLabel(text: string): string[] {
  const words = norm(text).split(' ')
  const lines: string[] = []
  let line = ''
  for (const w of words) {
    if (!line) line = w
    else if (line.length + 1 + w.length <= WRAP) line += ` ${w}`
    else {
      lines.push(line)
      line = w
    }
    while (line.length > WRAP) {
      lines.push(line.slice(0, WRAP))
      line = line.slice(WRAP)
    }
  }
  if (line) lines.push(line)
  return lines.length ? lines : ['']
}

export class LruCache<V> {
  readonly #map = new Map<string, V>()
  constructor(readonly max: number) {}
  get size(): number {
    return this.#map.size
  }
  get(key: string): V | undefined {
    const v = this.#map.get(key)
    if (v === undefined) return undefined
    this.#map.delete(key)
    this.#map.set(key, v)
    return v
  }
  set(key: string, value: V): void {
    this.#map.delete(key)
    this.#map.set(key, value)
    if (this.#map.size > this.max) this.#map.delete(this.#map.keys().next().value!)
  }
  has(key: string): boolean {
    return this.#map.has(key)
  }
}

export class LayoutTimeout extends Error {
  constructor() {
    super(`layout took longer than ${LAYOUT_TIMEOUT_MS} ms`)
  }
}

export const MONO = 'ui-monospace, SFMono-Regular, Menlo, monospace'
export const SUB_PX = 11
export const TAG_PX = 10
export const TAG_PAD = 8

let ctx: CanvasRenderingContext2D | null = null

export function textWidth(text: string, px = FONT_PX, mono = false): number {
  if (!ctx) {
    if (typeof document === 'undefined') return text.length * px * 0.6
    ctx = document.createElement('canvas').getContext('2d')
    if (!ctx) return text.length * px * 0.6
  }
  ctx.font = `${px}px ${mono ? MONO : diagramTokens().font}`
  return ctx.measureText(text).width
}

export interface Extra {
  text: string | null | undefined
  mono?: boolean
  px?: number
  maxLines?: number
  pad?: number
}

export const subExtra = (text: string | null | undefined): Extra => ({ text, mono: true, px: SUB_PX, maxLines: 3 })
export const tagExtra = (text: string | null | undefined): Extra => ({ text, mono: true, px: TAG_PX, maxLines: 1, pad: TAG_PAD })

const ELLIPSIS = '…'

export function fitLine(text: string, maxW: number, px: number, mono: boolean): string {
  if (textWidth(text, px, mono) <= maxW) return text
  let lo = 0
  let hi = text.length
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2)
    if (textWidth(text.slice(0, mid).trimEnd() + ELLIPSIS, px, mono) <= maxW) lo = mid
    else hi = mid - 1
  }
  return lo > 0 ? text.slice(0, lo).trimEnd() + ELLIPSIS : ELLIPSIS
}

function wrapWidth(text: string, maxW: number, px: number, mono: boolean): string[] {
  const fits = (s: string) => textWidth(s, px, mono) <= maxW
  const lines: string[] = []
  let line = ''
  for (const word of norm(text).split(' ')) {
    if (line && fits(`${line} ${word}`)) {
      line += ` ${word}`
      continue
    }
    if (line) lines.push(line)
    line = word
    while (!fits(line) && line.length > 1) {
      let n = line.length - 1
      while (n > 1 && !fits(line.slice(0, n))) n--
      lines.push(line.slice(0, n))
      line = line.slice(n)
    }
  }
  if (line) lines.push(line)
  return lines
}

export interface BoxText {
  label: string[]
  extras: { lines: string[]; shortened: boolean }[]
  size: Size
}

export interface BoxOptions {
  innerW?: number
  diamond?: boolean
}

export function boxText(label: string, extras: readonly Extra[] = [], { innerW, diamond }: BoxOptions = {}): BoxText {
  const labelLines = wrapLabel(label)
  const cap = Math.max(textWidth('0'.repeat(WRAP)), ...labelLines.map((l) => textWidth(l)))
  const shown = extras.map((x) => {
    const px = x.px ?? FONT_PX
    const mono = x.mono ?? false
    const pad = x.pad ?? 0
    const text = norm(x.text)
    if (!text) return { lines: [] as string[], shortened: false }
    const limit = cap - pad
    let lines = wrapWidth(text, limit, px, mono)
    let shortened = false
    if (x.maxLines !== undefined && lines.length > x.maxLines) {
      shortened = true
      lines = lines.slice(0, x.maxLines)
      lines[lines.length - 1] = fitLine(`${lines[lines.length - 1]!}${ELLIPSIS}`, limit, px, mono)
    }
    if (innerW !== undefined) {
      const clipped = lines.map((l) => fitLine(l, innerW - pad, px, mono))
      shortened ||= clipped.some((l, i) => l !== lines[i])
      lines = clipped
    }
    return { lines, shortened }
  })
  const widths = labelLines.map((l) => textWidth(l))
  extras.forEach((x, i) => {
    for (const l of shown[i]!.lines) widths.push(textWidth(l, x.px ?? FONT_PX, x.mono ?? false) + (x.pad ?? 0))
  })
  const h = Math.max(MIN_SIZE.h, Math.ceil(widths.length * LINE_PX + 2 * PAD_Y))
  let w = Math.max(...widths) + 2 * PAD_X
  if (diamond) {
    const b = h / 2 + 6
    widths.forEach((rowW, i) => {
      const d = Math.abs(i - (widths.length - 1) / 2) * LINE_PX + 6
      w = Math.max(w, (rowW + 8) / (1 - d / b) - 20)
    })
  }
  return { label: labelLines, extras: shown, size: { w: Math.max(MIN_SIZE.w, Math.ceil(w)), h } }
}

export function nodeSize(label: string, extras: readonly Extra[] = [], options: Pick<BoxOptions, 'diamond'> = {}): Size {
  return boxText(label, extras, options).size
}

export function labelSize(text: string | null | undefined): Size | undefined {
  const t = norm(text)
  return t ? { w: Math.ceil(textWidth(t, FONT_PX - 1) + 8), h: LINE_PX + 2 } : undefined
}

export function flattenElk(root: ElkNode): Layout {
  const out: Layout = { nodes: [], edges: [], groups: [], width: root.width ?? 0, height: root.height ?? 0 }
  const origin: Record<string, Point> = { [root.id]: { x: 0, y: 0 } }
  const visit = (n: ElkNode, ox: number, oy: number) => {
    const x = ox + (n.x ?? 0)
    const y = oy + (n.y ?? 0)
    origin[n.id] = { x, y }
    const box = { id: n.id.slice(2), x, y, w: n.width ?? 0, h: n.height ?? 0 }
    if (n.id.startsWith('g:')) {
      out.groups.push(box)
      for (const c of n.children ?? []) visit(c, x, y)
    } else out.nodes.push(box)
  }
  for (const c of root.children ?? []) visit(c, 0, 0)
  const edges = (n: ElkNode): ElkExtendedEdge[] => [...(n.edges ?? []), ...(n.children ?? []).flatMap(edges)]
  for (const e of edges(root)) {
    const o = origin[(e as { container?: string }).container ?? root.id] ?? { x: 0, y: 0 }
    const shift = (p: Point): Point => ({ x: p.x + o.x, y: p.y + o.y })
    const l = e.labels?.[0]
    out.edges.push({
      index: Number(e.id.slice(2)),
      sections: (e.sections ?? []).map((s) => ({
        start: shift(s.startPoint),
        bends: (s.bendPoints ?? []).map(shift),
        end: shift(s.endPoint),
      })),
      ...(l && l.x !== undefined && l.y !== undefined ? { label: { ...shift({ x: l.x, y: l.y }), w: l.width ?? 0, h: l.height ?? 0 } } : {}),
    })
  }
  return out
}

const cache = new LruCache<unknown>(64)
let elk: ElkApi | null = null
const pending = new Map<string, Promise<unknown>>()
let fontsReady: Promise<unknown> | null = null

export function elkPeek<T>(hash: string): T | undefined {
  return cache.get(hash) as T | undefined
}

export async function elkLayout<T>(hash: string, build: () => ElkNode, map: (root: ElkNode) => T): Promise<T> {
  const hit = cache.get(hash)
  if (hit !== undefined) return hit as T
  if (typeof document !== 'undefined' && document.fonts?.ready) {
    await (fontsReady ??= document.fonts.ready)
  }
  const again = cache.get(hash)
  if (again !== undefined) return again as T
  const { promise, reject } = Promise.withResolvers<T>()
  const timer = setTimeout(() => reject(new LayoutTimeout()), LAYOUT_TIMEOUT_MS)
  try {
    return await Promise.race([run(hash, build, map), promise])
  } finally {
    clearTimeout(timer)
  }
}

function run<T>(hash: string, build: () => ElkNode, map: (root: ElkNode) => T): Promise<T> {
  const inflight = pending.get(hash)
  if (inflight) return inflight as Promise<T>
  elk ??= new ELK()
  const p = elk
    .layout(build())
    .then((root) => {
      const l = map(root)
      cache.set(hash, l)
      return l
    })
    .finally(() => pending.delete(hash))
  pending.set(hash, p)
  return p
}
