import '../../settings/test-dom'
import { readFileSync } from 'node:fs'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { Panes } from '@/components/chat/Panes'
import { TileFrame } from '@/components/tiles/TileFrame'
import { SidebarProvider } from '@/components/ui/sidebar'
import { TooltipProvider } from '@/components/ui/tooltip'
import {
  hydrateWorkspaces,
  STORAGE_KEY,
  tileLeaf,
  usePanes,
  WORKSPACE_LAYOUTS_V2_KEY,
  WORKSPACES_STORAGE_KEY,
} from '@/lib/panes'
import { untile } from '@/lib/panes.testing'
import { openTile } from '@/lib/tiles'
import { GRAPH_FIXTURE } from './fixture'
import { setGraphSource } from './queries'
import GraphWindow from './Window'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({}) }))
vi.mock('@/lib/hotkeys', async (original) => ({ ...(await original<object>()), isMacDesktop: () => false }))
vi.mock('@/components/hud/queries', () => ({ useAttention: () => ({ data: [] }) }))

// Stub Canvas to verify mount/unmount and inline `visibility: visible` (which React Flow's NodeWrapper sets).
const canvasMounts = vi.hoisted(() => ({ current: 0 }))
vi.mock('./Canvas', () => ({
  default: function FakeCanvas() {
    canvasMounts.current += 1
    return h(
      'div',
      { 'data-testid': 'activity-canvas', className: 'react-flow relative size-full overflow-hidden' },
      h(
        'div',
        {
          className: 'react-flow__node react-flow__node-session',
          style: { visibility: 'visible', position: 'absolute', left: 10, top: 10 },
          'data-testid': 'activity-node',
        },
        'Trae: sessions…',
      ),
    )
  },
}))

const origClientW = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientWidth')
const origClientH = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientHeight')
const origRO = globalThis.ResizeObserver

let activeSubs = 0

beforeEach(() => {
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  // Give Trellis a real viewport size in jsdom so `view.visible` reflects active/background tab state accurately.
  Object.defineProperty(HTMLElement.prototype, 'clientWidth', { configurable: true, get: () => 1200 })
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', { configurable: true, get: () => 800 })
  globalThis.ResizeObserver = class {
    private cb: ResizeObserverCallback
    constructor(cb: ResizeObserverCallback) {
      this.cb = cb
    }
    observe(target: Element) {
      this.cb([{ target, contentRect: { width: 1200, height: 800 } } as ResizeObserverEntry], this as unknown as ResizeObserver)
    }
    unobserve() {}
    disconnect() {}
  } as unknown as typeof ResizeObserver

  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
  canvasMounts.current = 0
  activeSubs = 0
  setGraphSource({
    snapshot: async () => GRAPH_FIXTURE,
    subscribe: () => {
      activeSubs += 1
      return () => {
        activeSubs -= 1
      }
    },
  })
})

afterEach(() => {
  setGraphSource(null)
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  document.body.innerHTML = ''
  if (origClientW) Object.defineProperty(HTMLElement.prototype, 'clientWidth', origClientW)
  if (origClientH) Object.defineProperty(HTMLElement.prototype, 'clientHeight', origClientH)
  globalThis.ResizeObserver = origRO
})

async function mountWorkspace() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient()
  const renderLeaf = (id: string) => {
    if (id.includes('activity')) {
      return h(TileFrame, { title: 'Activity', onClose: () => undefined, children: h(GraphWindow) })
    }
    if (id.includes('settings')) {
      return h(TileFrame, {
        title: 'Appearance',
        onClose: () => undefined,
        children: h('div', { 'data-testid': 'settings-body' }, 'Settings › Appearance'),
      })
    }
    if (id.includes('jobs')) {
      return h(TileFrame, {
        title: 'Jobs',
        onClose: () => undefined,
        children: h('div', { 'data-testid': 'jobs-body' }, 'Background jobs'),
      })
    }
    return h('div', { 'data-body': id }, id)
  }
  await act(async () =>
    root.render(
      h(
        QueryClientProvider,
        { client: qc },
        h(TooltipProvider, null, h(SidebarProvider, null, h(Panes, { session: 'chat-a', kinds: ['view', 'jobs'], render: renderLeaf }))),
      ),
    ),
  )
  return { host, root }
}

test('Activity graph stops rendering when in a background tab behind Settings and restores cleanly when re-selected', async () => {
  const { host, root } = await mountWorkspace()
  let settingsLeaf = ''
  let activityLeaf = ''

  await act(async () => {
    settingsLeaf = tileLeaf(openTile({ kind: 'view', host: 'chat-a', key: '/settings/appearance', props: { path: '/settings/appearance', title: 'Appearance' } })!)
    activityLeaf = tileLeaf(openTile({ kind: 'view', host: 'chat-a', key: '/activity', props: { path: '/activity', title: 'Activity' } })!)
  })

  const ws = usePanes.getState().ws!
  await act(async () => {
    ws.dock(activityLeaf, { into: ws.view(settingsLeaf)!.panelId })
    ws.focus(activityLeaf)
  })
  // Allow the async snapshot + lazy Canvas chunk to settle while Activity is active.
  await act(async () => {
    await Promise.resolve()
    await new Promise((r) => setTimeout(r, 20))
  })

  const activityPane = host.querySelector<HTMLElement>(`[data-pane="${activityLeaf}"]`)!
  const region = activityPane.querySelector<HTMLElement>('[role="region"][aria-label*="Agent graph"]')
  expect(region).not.toBeNull()
  expect(region!.className).toContain('relative')
  expect(region!.className).toContain('overflow-hidden')
  expect(activityPane.querySelector('[data-testid="activity-node"]')).not.toBeNull()
  expect(activeSubs).toBe(1)

  // Switch to the Settings tab — Activity is now a background tab.
  await act(async () => {
    ws.focus(settingsLeaf)
  })

  // Activity's surface is marked inert + visibility:hidden by Trellis, AND GraphRegion renders nothing.
  const activitySurface = host.querySelector<HTMLElement>(`[data-trellis-part="surface"][data-view="${activityLeaf}"]`)!
  expect(activitySurface.hasAttribute('inert')).toBe(true)
  expect(host.querySelector('[data-testid="activity-canvas"]')).toBeNull()
  expect(host.querySelector('[data-testid="activity-node"]')).toBeNull()
  expect(host.querySelector('[role="region"][aria-label*="Agent graph"]')).toBeNull()
  // Nothing leaked outside Activity's pane (including document.body portals).
  expect(document.body.querySelector('[data-testid="activity-node"]')).toBeNull()
  expect(document.body.querySelector('[data-graph-legend]')).toBeNull()
  expect(activeSubs).toBe(0)
  // Settings remains active and visible.
  expect(host.querySelector('[data-testid="settings-body"]')).not.toBeNull()

  // Switch back to Activity — graph renders again inside its own pane.
  await act(async () => {
    ws.focus(activityLeaf)
  })
  await act(async () => {
    await Promise.resolve()
    await new Promise((r) => setTimeout(r, 20))
  })
  expect(activityPane.querySelector('[data-testid="activity-node"]')).not.toBeNull()
  expect(activeSubs).toBe(1)

  await act(async () => root.unmount())
})

test('Activity stays contained inside its own pane when tiled side by side with Settings', async () => {
  const { host, root } = await mountWorkspace()
  let settingsLeaf = ''
  let activityLeaf = ''

  await act(async () => {
    settingsLeaf = tileLeaf(openTile({ kind: 'view', host: 'chat-a', key: '/settings/appearance', props: { path: '/settings/appearance', title: 'Appearance' } })!)
    activityLeaf = tileLeaf(openTile({ kind: 'view', host: 'chat-a', key: '/activity', props: { path: '/activity', title: 'Activity' } })!)
  })

  const ws = usePanes.getState().ws!
  await act(async () => {
    ws.dock(activityLeaf, { beside: ws.view(settingsLeaf)!.panelId, edge: 'right' })
    ws.focus(settingsLeaf)
  })
  await act(async () => {
    await Promise.resolve()
    await new Promise((r) => setTimeout(r, 20))
  })

  const settingsPane = host.querySelector<HTMLElement>(`[data-pane="${settingsLeaf}"]`)!
  const activityPane = host.querySelector<HTMLElement>(`[data-pane="${activityLeaf}"]`)!
  const node = document.body.querySelector<HTMLElement>('[data-testid="activity-node"]')
  expect(node).not.toBeNull()
  expect(activityPane.contains(node)).toBe(true)
  expect(settingsPane.contains(node)).toBe(false)

  // Every ancestor from the graph region up to the tile body clips overflow.
  const tileBody = activityPane.querySelector<HTMLElement>('[data-tile-body]')!
  expect(tileBody.className).toContain('overflow-hidden')
  const region = activityPane.querySelector<HTMLElement>('[role="region"][aria-label*="Agent graph"]')!
  expect(region.className).toContain('relative')
  expect(region.className).toContain('overflow-hidden')

  await act(async () => root.unmount())
})

test('Activity graph renders nothing when hidden behind any other tile kind (e.g. jobs tile or chat tab)', async () => {
  const { host, root } = await mountWorkspace()
  let jobsLeaf = ''
  let activityLeaf = ''

  await act(async () => {
    jobsLeaf = tileLeaf(openTile({ kind: 'jobs', host: 'chat-a', props: {} })!)
    activityLeaf = tileLeaf(openTile({ kind: 'view', host: 'chat-a', key: '/activity', props: { path: '/activity', title: 'Activity' } })!)
  })

  const ws = usePanes.getState().ws!
  await act(async () => {
    ws.dock(activityLeaf, { into: ws.view(jobsLeaf)!.panelId })
    ws.focus(activityLeaf)
  })
  await act(async () => {
    await Promise.resolve()
    await new Promise((r) => setTimeout(r, 20))
  })
  expect(host.querySelector('[data-testid="activity-node"]')).not.toBeNull()

  // Switch to the Jobs tile tab — Activity stops rendering immediately.
  await act(async () => {
    ws.focus(jobsLeaf)
  })
  expect(host.querySelector('[data-testid="activity-node"]')).toBeNull()
  expect(host.querySelector('[data-testid="jobs-body"]')).not.toBeNull()
  expect(document.body.querySelector('[data-testid="activity-node"]')).toBeNull()

  await act(async () => root.unmount())
})

test('styles.css isolates Trellis surfaces and blocks visibility:visible children from bleeding out of inert tabs', () => {
  const css = readFileSync(new URL('../../../styles.css', import.meta.url), 'utf8')
  expect(css).toMatch(/\.trellis \[data-trellis-part='surface'\]\s*\{[^}]*isolation:\s*isolate/)
  expect(css).toMatch(/\.trellis \[data-trellis-part='surface'\]\[inert\]\s*\*[\s\S]*?visibility:\s*hidden\s*!important/)
})
