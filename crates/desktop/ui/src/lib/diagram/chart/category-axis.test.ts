// Category labels never overlap: the label layouts' drawn boxes (quads) are pairwise disjoint and stay on the chart,
// for the 2026-12-17 report (12 long labels squashed into one line) and the general cases around it.
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test } from 'vitest'
import { type BarChartData, BarChartSvg, barTip, layoutBarChart } from '@/components/chat/surface/diagrams/BarChart'
import { type LineChartData, layoutLineChart, lineTip } from '@/components/chat/surface/diagrams/LineChart'
import { layoutWaterfall } from '@/components/chat/surface/diagrams/Waterfall'
import type { DiagramTokens } from '@/lib/diagram-theme'
import { band } from '@/lib/diagram/scale'
import type { Point } from '@/lib/diagram/types'
import { clampLabel, labelWidth, layoutBottomLabels, layoutLeftLabels, ROT_MAX, wrapLabel } from './category-axis'
import { staticUnits } from './frame'

const TOKENS: DiagramTokens = { background: '#fff', foreground: '#111', primary: '#111', muted: '#ddd', mutedForeground: '#666', border: '#ccc', card: '#fafafa', accent: '#1d5f82', success: '#265c47', danger: '#8f2f1f', font: 'sans-serif', series: ['#1d5f82', '#265c47', '#3b5b8c', '#8a6d1f', '#7a3e7a', '#6b5e4f'] }

const REPORT: BarChartData = {
  title: 'File types by category (top 12 of 26)',
  labels: ['Office & docs', '3D meshes', 'Data & DBs', 'Images', 'Electronics/EDA', 'Firmware', 'Diagrams', 'Simulation', 'Point clouds', 'ML models', 'Mail/calendar', 'Audio/video'],
  series: [{ name: 'Formats', values: [19, 14, 12, 11, 10, 8, 7, 7, 7, 7, 6, 6] }],
}

/** Separating-axis test for two convex quads; touching edges do not count. */
function intersects(a: readonly Point[], b: readonly Point[]): boolean {
  for (const poly of [a, b]) {
    for (let i = 0; i < poly.length; i++) {
      const p = poly[i]!
      const q = poly[(i + 1) % poly.length]!
      const n = { x: q.y - p.y, y: p.x - q.x }
      const proj = (s: readonly Point[]) => s.map((v) => v.x * n.x + v.y * n.y)
      const pa = proj(a)
      const pb = proj(b)
      if (Math.max(...pa) <= Math.min(...pb) + 1e-6 || Math.max(...pb) <= Math.min(...pa) + 1e-6) return false
    }
  }
  return true
}

function expectDisjoint(quads: readonly (readonly Point[])[]) {
  const drawn = quads.filter((q) => q.length)
  for (let i = 0; i < drawn.length; i++) for (let j = i + 1; j < drawn.length; j++) expect(intersects(drawn[i]!, drawn[j]!), `labels ${i} and ${j} overlap`).toBe(false)
}

/** Ticks centred in the bands of `labels` spread over `[x0, x1]`, as the bar charts place them. */
function bandTicks(labels: readonly string[], x0: number, x1: number) {
  const cats = band(
    labels.map((_, i) => String(i)),
    [x0, x1],
    0.25,
  )
  return { ticks: labels.map((label, i) => ({ at: cats(String(i)) + cats.bandwidth / 2, label })), pitch: cats.step }
}

test('12 long labels on a 720 px axis do not overlap: rotated, every measured box disjoint, none cut', () => {
  const { ticks, pitch } = bandTicks(REPORT.labels, 44, 708)
  const l = layoutBottomLabels(ticks, pitch)
  expect(l.mode).toBe('rotate')
  expect(l.labels.every((k) => k.lines.length === 1 && !k.shortened)).toBe(true)
  expectDisjoint(l.labels.map((k) => k.quad))
  // The plot grows by what the rotated block takes beyond a flat line.
  expect(l.extra).toBeGreaterThan(0)
  expect(l.height).toBeCloseTo(Math.max(...l.labels.flatMap((k) => k.quad.map((q) => q.y))), 5)
})

test('labels go flat when they fit, wrap to two lines when that fits, and the boxes stay disjoint', () => {
  const flat = layoutBottomLabels(bandTicks(['Mon', 'Tue', 'Wed', 'Thu', 'Fri'], 44, 548).ticks, 100)
  expect(flat.mode).toBe('flat')
  expect(flat.extra).toBe(0)
  const two = ['Office & docs', '3D meshes', 'Data & DBs', 'Images', 'Point clouds']
  const { ticks, pitch } = bandTicks(two, 44, 344)
  const w = layoutBottomLabels(ticks, pitch)
  expect(w.mode).toBe('wrap')
  expect(w.labels[0]!.lines).toEqual(['Office &', 'docs'])
  expectDisjoint(w.labels.map((k) => k.quad))
  expect(wrapLabel('Electronics/EDA', 80)).toEqual(['Electronics/', 'EDA'])
  expect(wrapLabel('Supercalifragilistic', 40)).toBeNull()
})

test('rotated labels past ROT_MAX end in an ellipsis; too many to fit thin to every k-th, still disjoint', () => {
  const long = 'A very long category name that goes on and on'
  const one = layoutBottomLabels([{ at: 300, label: long }], 20)
  expect(one.mode).toBe('rotate')
  expect(one.labels[0]!.shortened).toBe(true)
  expect(one.labels[0]!.lines[0]!.endsWith('…')).toBe(true)
  expect(labelWidth(one.labels[0]!.lines[0]!)).toBeLessThanOrEqual(ROT_MAX)
  const many = Array.from({ length: 120 }, (_, i) => `category number ${i}`)
  const { ticks, pitch } = bandTicks(many, 44, 708)
  const l = layoutBottomLabels(ticks, pitch)
  expect(l.mode).toBe('rotate')
  const shown = l.labels.filter((k) => k.lines.length)
  expect(shown.length).toBeGreaterThan(10)
  expect(shown.length).toBeLessThan(many.length)
  expectDisjoint(l.labels.map((k) => k.quad))
})

test('left labels wrap or cut to the gutter and rows never overlap', () => {
  const labels = ['Short', 'A label long enough to need two lines here', 'Antidisestablishmentarianism-and-more-words-attached']
  const ticks = labels.map((label, i) => ({ at: 40 + i * 28, label }))
  const l = layoutLeftLabels(ticks, 28, 120, 200)
  expect(l.width).toBeLessThanOrEqual(120)
  expect(l.labels[0]!.lines).toEqual(['Short'])
  expect(l.labels[1]!.lines.length).toBe(2)
  expect(l.labels[2]!.shortened).toBe(true)
  for (const k of l.labels) for (const line of k.lines) expect(labelWidth(line)).toBeLessThanOrEqual(120)
  expectDisjoint(l.labels.map((k) => k.quad))
  expect(clampLabel('one two three four five six seven', 40, 2)).toEqual({ lines: ['one', 'two t…'], shortened: true })
})

test('the reported BarChart turns horizontal: labels whole in a measured gutter, inside the chart, disjoint', () => {
  const l = layoutBarChart(REPORT, [], TOKENS)
  expect(l.horizontal).toBe(true)
  const left = l.catAxis.left!
  expect(left.labels.map((k) => k.lines.join(' '))).toEqual(REPORT.labels)
  expectDisjoint(left.labels.map((k) => k.quad))
  for (const k of left.labels) for (const q of k.quad) expect(q.x).toBeGreaterThanOrEqual(0)
  expect(Math.max(...left.labels.flatMap((k) => k.quad.map((q) => q.x)))).toBeLessThanOrEqual(l.plot.x)
  // Value labels at the bar ends stay inside the chart.
  for (const b of l.bars) expect(b.at.x + labelWidth(String(b.value))).toBeLessThanOrEqual(l.W)
  // Sequences keep their left-to-right order: dates rotate instead.
  const dates = layoutBarChart({ labels: Array.from({ length: 30 }, (_, i) => `2026-12-${String(i + 1).padStart(2, '0')}`), series: [{ name: 'n', values: Array.from({ length: 30 }, () => 1) }] }, [], TOKENS)
  expect(dates.horizontal).toBe(false)
  expect(dates.catAxis.bottom!.mode).toBe('rotate')
})

test('an explicitly vertical BarChart, a LineChart and a Waterfall with the same labels rotate them inside the chart', () => {
  const bar = layoutBarChart({ ...REPORT, variant: 'grouped' }, [], TOKENS)
  const line = layoutLineChart({ labels: REPORT.labels, series: REPORT.series } as LineChartData, [], TOKENS)
  const fall = layoutWaterfall({ steps: REPORT.labels.map((label, i) => ({ label, value: i })) })
  for (const [l, a] of [
    [bar, bar.catAxis.bottom!],
    [line, line.catAxis],
    [fall, fall.catAxis],
  ] as const) {
    expect(a.mode).toBe('rotate')
    expectDisjoint(a.labels.map((k) => k.quad))
    expect(a.minX).toBeGreaterThanOrEqual(0)
    expect(a.maxX).toBeLessThanOrEqual(l.W)
    // The block fits between the plot and the chart's bottom edge.
    expect(l.plot.y + l.plot.h + a.height).toBeLessThanOrEqual(l.H)
  }
})

test('the hover tooltip is the hovered datum — label, series, value with unit — never the chart title', () => {
  const l = layoutBarChart({ ...REPORT, unit: 'formats' }, [], TOKENS)
  const eda = l.bars.find((b) => b.label === 'Electronics/EDA')!
  expect(barTip(l, { ...REPORT, unit: 'formats' }, eda.id)).toEqual({ title: 'Electronics/EDA', rows: [{ label: 'Formats', value: '10 formats' }] })
  expect(barTip(l, REPORT, 'nope')).toBeNull()
  const lp: LineChartData = { title: 'Latency', labels: ['a', 'b'], unit: 'ms', series: [{ name: 'p95', values: [3, 4] }] }
  expect(lineTip(layoutLineChart(lp, [], TOKENS), lp, 'b/p95')).toEqual({ title: 'b', rows: [{ label: 'p95', value: '4 ms' }] })
  // No root `<title>`: the browser would show the chart title as the native tooltip of every bar.
  const html = renderToStaticMarkup(createElement(BarChartSvg, { props: REPORT, layout: layoutBarChart(REPORT, [], TOKENS), tokens: TOKENS, units: staticUnits(), id: 'r' }))
  expect(html).not.toContain(`<title>${REPORT.title}`)
  expect(html).not.toMatch(/<svg[^>]*>(<desc[^>]*>[^<]*<\/desc>)?<title/)
  expect(html).toMatch(/<text id="barchart-r-title"[^>]*>File types by category/)
})
