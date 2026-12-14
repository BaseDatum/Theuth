import '../settings/test-dom'
import { act, createElement as h, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, expect, test, vi } from 'vitest'
import { HOME, Surface, type View } from './DiagramFrame'

// The module reads the connection, the CSS tokens, the tooltip provider and the theme at import; none exist here.
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { message: vi.fn(), error: vi.fn() }) }))
vi.mock('@/lib/rpc', () => ({ useApi: () => ({}) }))
vi.mock('@/components/ui/tooltip', () => ({ Tooltip: ({ children }: { children: unknown }) => children, TooltipTrigger: ({ children }: { children: unknown }) => children, TooltipContent: () => null }))
vi.mock('@/lib/theme', () => ({ subscribeDark: () => () => {} }))
vi.mock('@/lib/diagram-theme', () => ({
  diagramTokens: () => ({ background: '#fff', foreground: '#111', primary: '#111', muted: '#ddd', mutedForeground: '#666', border: '#ccc', card: '#fafafa', accent: '#1d5f82', success: '#265c47', danger: '#8f2f1f', font: 'sans-serif', series: [] }),
}))

// The owner's 2026-12-11 rule: a diagram read inline in the session view zooms only on ⌘+scroll (Apple) / Ctrl+scroll
// (elsewhere) — which is also what a trackpad pinch sends — and a plain wheel scrolls the transcript. A diagram in a
// tile, a popped-out window, a whiteboard card, fullscreen or the artifact view keeps zooming on any wheel.

let host: HTMLDivElement | null = null
let root: Root | null = null

afterEach(async () => {
  await act(async () => root?.unmount())
  host?.remove()
  root = null
  host = null
})

/** Mount a surface and hand back the element plus the view updates it asked for. */
async function mount(wheelZoom?: 'always' | 'modifier') {
  const updates: Array<(v: View) => View> = []
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
  await act(async () => {
    root!.render(
      h(Surface, {
        content: { svg: '<svg data-testid="drawing"></svg>' },
        view: HOME,
        onView: (f) => updates.push(f),
        ...(wheelZoom ? { wheelZoom } : {}),
      }) as ReactNode,
    )
  })
  const el = host.querySelector<HTMLDivElement>('[role="application"]')!
  expect(el).toBeTruthy()
  const wheel = (init: { deltaY: number; ctrlKey?: boolean; metaKey?: boolean }) => {
    const e = new window.WheelEvent('wheel', { deltaY: init.deltaY, ctrlKey: init.ctrlKey ?? false, metaKey: init.metaKey ?? false, bubbles: true, cancelable: true })
    el.dispatchEvent(e)
    return e
  }
  const zoomed = () => {
    let v = HOME
    for (const f of updates) v = f(v)
    return v
  }
  return { el, wheel, updates, zoomed }
}

test('session view (modifier): a plain wheel scrolls the transcript and does not zoom the diagram', async () => {
  const { wheel, updates } = await mount('modifier')
  const e = wheel({ deltaY: -120 })
  expect(updates).toHaveLength(0)
  expect(e.defaultPrevented).toBe(false)
})

test('session view (modifier): ⌘+scroll zooms about the cursor and stops the page scrolling', async () => {
  const { wheel, zoomed } = await mount('modifier')
  const e = wheel({ deltaY: -120, metaKey: true })
  expect(e.defaultPrevented).toBe(true)
  expect(zoomed().s).toBeGreaterThan(HOME.s)
})

test('session view (modifier): Ctrl+scroll zooms — the ctrl+wheel a trackpad pinch sends keeps working', async () => {
  const { wheel, zoomed } = await mount('modifier')
  const e = wheel({ deltaY: 120, ctrlKey: true })
  expect(e.defaultPrevented).toBe(true)
  expect(zoomed().s).toBeLessThan(HOME.s)
})

test('a pane, a window, a whiteboard card and the fullscreen view keep today\'s behaviour: any wheel zooms', async () => {
  const { wheel, zoomed } = await mount()
  const e = wheel({ deltaY: -120 })
  expect(e.defaultPrevented).toBe(true)
  expect(zoomed().s).toBeGreaterThan(HOME.s)
})

test('fingers still pinch: two touches are taken by the surface in both modes, a single one is left alone', async () => {
  for (const mode of ['modifier', 'always'] as const) {
    const { el } = await mount(mode)
    const touch = (count: number) => {
      const e = new window.Event('touchmove', { bubbles: true, cancelable: true })
      Object.defineProperty(e, 'touches', { value: Array.from({ length: count }, () => ({})) })
      el.dispatchEvent(e)
      return e
    }
    expect(touch(2).defaultPrevented, mode).toBe(true)
    expect(touch(1).defaultPrevented, mode).toBe(false)
  }
})
