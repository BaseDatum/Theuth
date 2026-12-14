import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { expect, test, vi } from 'vitest'
import { DiagramFrame } from './DiagramFrame'
import { BareSurface } from './surface/bare'
import { ScrollZoomNeedsModifier } from './surface/scroll-zoom'

// The frame reads the connection, the CSS tokens and the tooltip provider; none exist off the DOM.
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { message: vi.fn(), error: vi.fn() }) }))
vi.mock('@/lib/rpc', () => ({ useApi: () => ({}) }))
vi.mock('@/components/ui/tooltip', () => ({ Tooltip: ({ children }: { children: unknown }) => children, TooltipTrigger: ({ children }: { children: unknown }) => children, TooltipContent: () => null }))
vi.mock('@/lib/theme', () => ({ subscribeDark: () => () => {} }))
vi.mock('@/lib/diagram-theme', () => ({
  diagramTokens: () => ({ background: '#fff', foreground: '#111', primary: '#111', muted: '#ddd', mutedForeground: '#666', border: '#ccc', card: '#fafafa', accent: '#1d5f82', success: '#265c47', danger: '#8f2f1f', font: 'sans-serif', series: [] }),
}))

const svg = () => createElement('svg', { 'data-testid': 'drawing' })
const frame = (props: { fill?: boolean } = {}) => renderToStaticMarkup(createElement(DiagramFrame, { name: 'g-1', label: 'graph', kind: 'graph-block', ...props }, svg()))
const classesOf = (html: string, re: RegExp) => (html.match(re)?.[1] ?? '').split(/\s+/).filter(Boolean)
/** The frame's own element, the box around the pan/zoom surface, and the toolbar. */
const outer = (html: string) => classesOf(html, /^<div class="([^"]*)" data-streamdown/)
const canvas = (html: string) => classesOf(html, /<div(?: class="([^"]*)")?><div data-pinch-zoom="exempt"/)
const toolbar = (html: string) => classesOf(html, /<div class="([^"]*group-hover:opacity-100[^"]*)"/)
const surfaceTokens = (list: string[]) => list.filter((c) => /^(border|bg-|shadow|ring|rounded|p-)/.test(c))

test('an inline diagram block has no fill, no outline and no rounding on the card or the canvas: it sits on the session surface', () => {
  const html = frame()
  expect(surfaceTokens(outer(html))).toEqual([])
  expect(surfaceTokens(canvas(html))).toEqual([])
  expect(outer(html)).toContain('group')
  expect(html).toContain('data-flat="true"')
  expect(html).toContain('data-testid="drawing"')
})

test('the controls stay reachable without the card: labelled buttons, revealed on hover, on keyboard focus and on touch', () => {
  const html = frame()
  for (const label of ['Copy PNG', 'Fullscreen']) expect(html).toMatch(new RegExp(`<button[^>]*aria-label="${label}"`))
  expect(html).not.toMatch(/<button[^>]*tabindex="-1"/)
  const bar = toolbar(html)
  expect(bar).toEqual(expect.arrayContaining(['opacity-0', 'group-hover:opacity-100', 'focus-within:opacity-100', 'pointer-coarse:opacity-100']))
  expect(bar).not.toContain('hidden')
  // The label is a quiet header with no fill.
  expect(html).toMatch(/<div class="[^"]*font-mono[^"]*">graph<\/div>/)
  expect(html).not.toMatch(/<div class="[^"]*bg-[^"]*font-mono/)
})

test('the session view gates wheel-zoom to the platform gesture; a fill host and a whiteboard card keep any-wheel zoom', () => {
  const gated = (props: { fill?: boolean } = {}) =>
    renderToStaticMarkup(createElement(ScrollZoomNeedsModifier.Provider, { value: true }, createElement(DiagramFrame, { name: 'g-1', label: 'graph', kind: 'graph-block', ...props }, svg())))
  const html = gated()
  expect(html).toContain('data-wheel-zoom="modifier"')
  expect(html).toMatch(/aria-label="Diagram; drag to pan, (⌘|Ctrl)\+scroll or pinch to zoom, double-click to reset"/)
  // Outside the session view (a pane, a window, a whiteboard card, fullscreen, an artifact view): today's wheel-zooms.
  expect(frame()).not.toContain('data-wheel-zoom')
  expect(gated({ fill: true })).not.toContain('data-wheel-zoom')
  const bare = renderToStaticMarkup(
    createElement(ScrollZoomNeedsModifier.Provider, { value: true }, createElement(BareSurface.Provider, { value: true }, createElement(DiagramFrame, { name: 'g-1', label: 'graph', kind: 'graph-block' }, svg()))),
  )
  expect(bare).not.toContain('data-wheel-zoom')
})

test('a fill host (panel, artifact view) keeps its card; a whiteboard card stays the bare frame it was', () => {
  const filled = frame({ fill: true })
  expect(filled).not.toContain('data-flat')
  expect(outer(filled)).toEqual(expect.arrayContaining(['border', 'bg-layer-1']))
  expect(canvas(filled)).toEqual(expect.arrayContaining(['border', 'bg-background']))
  const bare = renderToStaticMarkup(createElement(BareSurface.Provider, { value: true }, createElement(DiagramFrame, { name: 'g-1', label: 'graph', kind: 'graph-block' }, svg())))
  expect(bare).not.toContain('data-flat')
  expect(surfaceTokens(outer(bare))).toEqual([])
})
