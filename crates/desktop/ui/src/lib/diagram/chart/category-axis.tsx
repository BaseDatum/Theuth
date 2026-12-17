// Tick labels that never overlap. A bottom axis gets its labels flat when each fits its slot, else word-wrapped to two
// lines, else rotated 40° (the plot grows downwards to hold them; a label longer than `ROT_MAX` ends in `…`, the full
// text in its `<title>`; when even rotated labels would touch, every k-th is drawn). A left axis (horizontal bars)
// gets up to two wrapped lines per row in a measured gutter, the rest cut with `…`. Every label carries its drawn box
// as a quad so tests can prove no two intersect.
import type { DiagramTokens } from '../../diagram-theme'
import { MONO, type Tick, TICK_PX, TITLE_PX } from '../axes'
import type { Point } from '../types'

/** Tick mark length and the gap between it and its label (as `Axis`). */
export const TICK_LEN = 4
export const TICK_GAP = 3
/** Height of one label line. */
export const LINE_H = TICK_PX + 2
/** Least free space between two neighbouring labels. */
export const LABEL_GAP = 6
/** Rotation of labels that fit neither flat nor wrapped, degrees. */
export const ANGLE = 40
/** Longest rotated label (px along the text); longer ones end in `…`. */
export const ROT_MAX = 132
/** Lines a wrapped label may take. */
export const MAX_LINES = 2
/** Height a flat one-line label block takes under the axis line (what `AXIS_INSET.bottomNoTitle` was sized for). */
export const FLAT_H = TICK_LEN + TICK_GAP + LINE_H

const ELLIPSIS = '…'
const RAD = (ANGLE * Math.PI) / 180
const SIN = Math.sin(RAD)
const COS = Math.cos(RAD)

/** A font to measure text in. */
export interface Font {
  px: number
  family: string
  weight?: number
}
/** The tick label font. */
export const TICK_FONT: Font = { px: TICK_PX, family: MONO }

let ctx: CanvasRenderingContext2D | null | undefined
/** Width of `text` in `font`: canvas `measureText` in a browser, `0.6 em` per character without a DOM. */
export function labelWidth(text: string, font: Font = TICK_FONT): number {
  if (ctx === undefined) ctx = typeof document === 'undefined' ? null : document.createElement('canvas').getContext('2d')
  if (!ctx) return text.length * font.px * 0.6
  ctx.font = `${font.weight ?? 400} ${font.px}px ${font.family}`
  return ctx.measureText(text).width
}

/** `text` cut to the longest prefix that, with `…`, is at most `maxW` wide in `font`; unchanged when it fits. */
export function ellipsize(text: string, maxW: number, font: Font = TICK_FONT): string {
  if (labelWidth(text, font) <= maxW) return text
  let lo = 0
  let hi = text.length
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2)
    if (labelWidth(text.slice(0, mid).trimEnd() + ELLIPSIS, font) <= maxW) lo = mid
    else hi = mid - 1
  }
  return text.slice(0, lo).trimEnd() + ELLIPSIS
}

/** The longest run of whole break pieces (split after a space, `/` or `-`) from the start of `text` at most `maxW` wide; `''` when the first piece is wider. */
function head(text: string, maxW: number): string {
  let cur = ''
  for (const p of text.match(/[^\s/-]*[\s/-]+|[^\s/-]+$/g) ?? [text]) {
    if (labelWidth((cur + p).trimEnd()) > maxW) break
    cur += p
  }
  return cur.trimEnd()
}

/**
 * Greedy wrap of `text` at break opportunities (`Electronics/EDA` → `Electronics/` `EDA`) into lines at most `maxW`
 * wide; `null` when a piece alone is wider or it takes more than `maxLines` lines.
 */
export function wrapLabel(text: string, maxW: number, maxLines = MAX_LINES): string[] | null {
  const lines: string[] = []
  let rest = text.trim()
  while (rest) {
    const line = head(rest, maxW)
    if (!line || lines.length === maxLines) return null
    lines.push(line)
    rest = rest.slice(line.length).trimStart()
  }
  return lines
}

/** `text` in at most `maxLines` lines of `maxW`: wrapped where it can, the last shown line cut with `…`. */
export function clampLabel(text: string, maxW: number, maxLines = MAX_LINES): { lines: string[]; shortened: boolean } {
  const whole = wrapLabel(text, maxW, maxLines)
  if (whole) return { lines: whole, shortened: false }
  const lines: string[] = []
  let rest = text.trim()
  while (lines.length < maxLines - 1) {
    const line = head(rest, maxW)
    if (!line) break
    lines.push(line)
    rest = rest.slice(line.length).trimStart()
  }
  lines.push(ellipsize(rest, maxW))
  return { lines, shortened: true }
}

export type LabelMode = 'flat' | 'wrap' | 'rotate'

export interface AxisLabel {
  /** Pixel position of the tick along the axis. */
  at: number
  /** Lines drawn (empty when thinned out). */
  lines: string[]
  full: string
  /** Some of `full` is not drawn: carry it as a `<title>`. */
  shortened: boolean
  /** The drawn text's box: corners in svg x and y below the axis line (`y` 0 = the line), clockwise. */
  quad: Point[]
}

export interface BottomLabels {
  mode: LabelMode
  labels: AxisLabel[]
  /** Depth the label block takes under the axis line. */
  height: number
  /** Extra depth over a flat one-line block, for the plot's bottom inset. */
  extra: number
  /** Leftmost and rightmost x any label reaches. */
  minX: number
  maxX: number
}

const box = (x0: number, y0: number, x1: number, y1: number): Point[] => [
  { x: x0, y: y0 },
  { x: x1, y: y0 },
  { x: x1, y: y1 },
  { x: x0, y: y1 },
]

/** Where a rotated label's anchor (its text end, at the tick) sits under the axis line. */
export const ROT_TOP = TICK_LEN + 2 + (LINE_H / 2) * COS

/** The quad of a rotated label `len` long ending at `(at, ROT_TOP)`, running up-right at `ANGLE`. */
function rotatedQuad(at: number, len: number): Point[] {
  const u = { x: COS, y: -SIN }
  const n = { x: SIN, y: COS }
  const h = LINE_H / 2
  const p = (s: number, t: number): Point => ({ x: at + s * u.x + t * n.x, y: ROT_TOP + s * u.y + t * n.y })
  return [p(-len, -h), p(0, -h), p(0, h), p(-len, h)]
}

/**
 * Labels of a bottom axis whose ticks are `pitch` px apart: flat → two-line wrap → rotated (ellipsized past
 * `ROT_MAX`, thinned to every k-th when the rotated strips would still touch).
 */
export function layoutBottomLabels(ticks: readonly Tick[], pitch: number): BottomLabels {
  const avail = Math.max(0, pitch - LABEL_GAP)
  const widths = ticks.map((k) => labelWidth(k.label))
  const top = TICK_LEN + TICK_GAP
  const finish = (mode: LabelMode, labels: AxisLabel[]): BottomLabels => {
    const pts = labels.flatMap((l) => (l.lines.length ? l.quad : []))
    const height = pts.length ? Math.max(FLAT_H, ...pts.map((q) => q.y)) : FLAT_H
    return {
      mode,
      labels,
      height,
      extra: Math.max(0, Math.ceil(height - FLAT_H)),
      minX: pts.length ? Math.min(...pts.map((q) => q.x)) : 0,
      maxX: pts.length ? Math.max(...pts.map((q) => q.x)) : 0,
    }
  }
  if (widths.every((w) => w <= avail)) {
    return finish(
      'flat',
      ticks.map((k, i) => ({ at: k.at, lines: [k.label], full: k.label, shortened: false, quad: box(k.at - widths[i]! / 2, top, k.at + widths[i]! / 2, top + LINE_H) })),
    )
  }
  const wrapped = ticks.map((k) => wrapLabel(k.label, avail))
  if (wrapped.every((w) => w !== null)) {
    return finish(
      'wrap',
      ticks.map((k, i) => {
        const lines = wrapped[i]!
        const w = Math.max(...lines.map((l) => labelWidth(l)))
        return { at: k.at, lines, full: k.label, shortened: false, quad: box(k.at - w / 2, top, k.at + w / 2, top + lines.length * LINE_H) }
      }),
    )
  }
  // Rotated strips `pitch` apart are `pitch·sin` apart across the text: thin to every k-th when that is under a line.
  const stride = pitch > 0 ? Math.max(1, Math.ceil((LINE_H + 2) / (pitch * SIN))) : ticks.length || 1
  return finish(
    'rotate',
    ticks.map((k, i) => {
      if (i % stride !== 0) return { at: k.at, lines: [], full: k.label, shortened: true, quad: [] }
      const shown = ellipsize(k.label, ROT_MAX)
      return { at: k.at, lines: [shown], full: k.label, shortened: shown !== k.label, quad: rotatedQuad(k.at, labelWidth(shown)) }
    }),
  )
}

export interface RowLabel {
  at: number
  lines: string[]
  full: string
  shortened: boolean
  /** Drawn box: x left of the axis line, y around `at`. */
  quad: Point[]
}

export interface LeftLabels {
  labels: RowLabel[]
  /** Width of the widest drawn label: the gutter left of the tick marks. */
  width: number
}

/**
 * Labels of a left axis with rows `pitch` px apart at `axisX`: as many lines as fit the row (at most two), at most
 * `maxW` wide, wrapped and then cut with `…`.
 */
export function layoutLeftLabels(ticks: readonly Tick[], pitch: number, maxW: number, axisX = 0): LeftLabels {
  const lines = Math.max(1, Math.min(MAX_LINES, Math.floor(pitch / LINE_H)))
  const right = axisX - TICK_LEN - TICK_GAP
  const fitted = ticks.map((k) => (labelWidth(k.label) <= maxW ? { lines: [k.label], shortened: false } : clampLabel(k.label, maxW, lines)))
  const widths = fitted.map((f) => Math.max(0, ...f.lines.map((l) => labelWidth(l))))
  return {
    width: Math.ceil(Math.max(0, ...widths)),
    labels: ticks.map((k, i) => {
      const f = fitted[i]!
      const h = f.lines.length * LINE_H
      return { at: k.at, ...f, full: k.label, quad: box(right - widths[i]!, k.at - h / 2, right, k.at + h / 2) }
    }),
  }
}

/** A bottom axis line with tick marks at every tick and the laid-out labels; the title under the label block. */
export function BottomAxis({ at, span, labels: l, tokens: t, title }: { at: number; span: [number, number]; labels: BottomLabels; tokens: DiagramTokens; title?: string | null }) {
  return (
    <g aria-hidden>
      <line x1={span[0]} y1={at} x2={span[1]} y2={at} stroke={t.border} strokeWidth={1} shapeRendering="crispEdges" />
      {l.labels.map((k, i) => (
        <g key={i}>
          <line x1={k.at} y1={at} x2={k.at} y2={at + TICK_LEN} stroke={t.border} strokeWidth={1} shapeRendering="crispEdges" />
          {k.lines.length > 0 &&
            (l.mode === 'rotate' ? (
              <text transform={`translate(${r(k.at)} ${r(at + ROT_TOP)}) rotate(-${ANGLE})`} textAnchor="end" dominantBaseline="central" fontFamily={MONO} fontSize={TICK_PX} fill={t.mutedForeground}>
                {k.shortened && <title>{k.full}</title>}
                {k.lines[0]}
              </text>
            ) : (
              <text x={k.at} y={at + TICK_LEN + TICK_GAP + TICK_PX} textAnchor="middle" fontFamily={MONO} fontSize={TICK_PX} fill={t.mutedForeground}>
                {k.lines.length === 1
                  ? k.lines[0]
                  : k.lines.map((line, j) => (
                      <tspan key={j} x={k.at} dy={j === 0 ? 0 : LINE_H}>
                        {line}
                      </tspan>
                    ))}
              </text>
            ))}
        </g>
      ))}
      {title && (
        <text x={(span[0] + span[1]) / 2} y={at + 34 + l.extra} textAnchor="middle" fontFamily={t.font} fontSize={TITLE_PX} fill={t.mutedForeground}>
          {title}
        </text>
      )}
    </g>
  )
}

/** A left axis line with row labels right-aligned before the tick marks; the rotated title left of the gutter. */
export function LeftAxis({ at, span, labels: l, tokens: t, title }: { at: number; span: [number, number]; labels: LeftLabels; tokens: DiagramTokens; title?: string | null }) {
  const x = at - TICK_LEN - TICK_GAP
  return (
    <g aria-hidden>
      <line x1={at} y1={span[0]} x2={at} y2={span[1]} stroke={t.border} strokeWidth={1} shapeRendering="crispEdges" />
      {l.labels.map((k, i) => (
        <g key={i}>
          <line x1={at - TICK_LEN} y1={k.at} x2={at} y2={k.at} stroke={t.border} strokeWidth={1} shapeRendering="crispEdges" />
          <text x={x} y={k.at} dy="0.32em" textAnchor="end" fontFamily={MONO} fontSize={TICK_PX} fill={t.mutedForeground}>
            {k.shortened && <title>{k.full}</title>}
            {k.lines.length === 1
              ? k.lines[0]
              : k.lines.map((line, j) => (
                  <tspan key={j} x={x} dy={j === 0 ? `${-((k.lines.length - 1) * LINE_H) / 2 / TICK_PX + 0.32}em` : LINE_H}>
                    {line}
                  </tspan>
                ))}
          </text>
        </g>
      ))}
      {title && (
        <text transform={`translate(${r(x - l.width - 10)} ${(span[0] + span[1]) / 2}) rotate(-90)`} textAnchor="middle" fontFamily={t.font} fontSize={TITLE_PX} fill={t.mutedForeground}>
          {title}
        </text>
      )}
    </g>
  )
}

/** Room a left-axis title takes beside the gutter. */
export const LEFT_TITLE_W = 18

const r = (v: number) => Math.round(v * 100) / 100
