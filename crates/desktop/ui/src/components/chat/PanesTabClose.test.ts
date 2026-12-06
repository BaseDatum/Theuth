import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { hydrateWorkspaces, STORAGE_KEY, tileLeaf, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { untile } from '@/lib/panes.testing'
import { leafLabel, resetTrace, setTrace } from '@/lib/trace'
import { openTile, tileId } from '@/lib/tiles'
import { Panes } from './Panes'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({}) }))
vi.mock('@/lib/hotkeys', async (original) => ({ ...(await original<object>()), isMacDesktop: () => true }))

beforeEach(() => {
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  for (const key of [STORAGE_KEY, WORKSPACES_STORAGE_KEY, WORKSPACE_LAYOUTS_V2_KEY]) localStorage.removeItem(key)
  hydrateWorkspaces()
})
afterEach(() => {
  untile()
  document.body.innerHTML = ''
})

const ancestor = (a: Node, b: Node): Node | null => {
  for (let n: Node | null = a; n; n = n.parentNode) if (n.contains(b)) return n
  return null
}

/**
 * The real `Panes` workspace: chat `a` in one panel, two tiles (`first`, then `second` as the active one) as the tabs of
 * another, so `first` is an inactive tab of a panel that does not hold the focus.
 */
async function mount() {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const body = (id: string) => h('div', { 'data-body': id }, id)
  await act(async () =>
    root.render(h(QueryClientProvider, { client: new QueryClient() }, h(SidebarProvider, null, h(Panes, { session: 'a', kinds: ['jobs', 'prompt', 'view'], render: body })))),
  )
  await act(async () => void openTile({ kind: 'jobs', host: 'a', props: {} }))
  await act(async () => void openTile({ kind: 'prompt', host: 'a', props: {} }))
  const ws = usePanes.getState().ws!
  const first = tileLeaf(tileId('prompt', 'a'))
  const second = tileLeaf(tileId('jobs', 'a'))
  await act(async () => ws.dock(first, { into: ws.view(second)!.panelId }))
  await act(async () => ws.dock(second, { into: ws.view(first)!.panelId }))
  const tab = (leaf: string) => [...host.querySelectorAll<HTMLElement>('[data-trellis-part="tab"]')].find((t) => t.dataset.view === leaf)
  return { host, first, second, tab }
}

/** A mouse event as the browser makes it; `click` goes to the common ancestor of the press and release targets. */
const fire = (type: string, el: Node) => el.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, pointerId: 1 } as MouseEventInit))

// Regression pin: pins today's behaviour only. qa's release bug did not reproduce in jsdom or real WebKit (01a24c36), so this is not proof of a fix.
test("regression pin (pins current behaviour; qa's release bug is not reproduced in jsdom or WebKit, see 01a24c36): one full press on an inactive tab’s × in another panel closes that tab", async () => {
  const { first, second, tab } = await mount()
  expect(tab(second)!.getAttribute('aria-selected')).toBe('true')
  expect(tab(first)!.getAttribute('aria-selected')).toBe('false')
  const closeOf = () => tab(first)?.querySelector('[data-trellis-part="tab-close"]') ?? null
  const down = closeOf()!

  for (const type of ['pointerdown', 'mousedown']) await act(async () => void fire(type, down))
  // The press must not activate the tab nor rebuild its ×: a replaced node would send the click to the tab (an activate).
  expect(closeOf()).toBe(down)
  expect(down.isConnected).toBe(true)
  expect(tab(first)!.getAttribute('aria-selected')).toBe('false')

  const up = closeOf()!
  for (const type of ['pointerup', 'mouseup']) await act(async () => void fire(type, up))
  await act(async () => void fire('click', ancestor(down, up)!))

  expect(usePanes.getState().leaves).not.toContain(first)
  expect(tab(first)).toBeUndefined()
  expect(usePanes.getState().leaves).toContain(second)
})

test('with the interaction trace on, the press on an inactive tab’s × records the × click and the close of that tile', async () => {
  setTrace(true, false)
  try {
    const { first, tab } = await mount()
    const down = tab(first)!.querySelector('[data-trellis-part="tab-close"]')!
    for (const type of ['pointerdown', 'mousedown']) await act(async () => void fire(type, down))
    const up = tab(first)!.querySelector('[data-trellis-part="tab-close"]')!
    for (const type of ['pointerup', 'mouseup']) await act(async () => void fire(type, up))
    await act(async () => void fire('click', ancestor(down, up)!))
    const log = (window as unknown as { __theuthTrace: Array<Record<string, unknown>> }).__theuthTrace
    expect(log.find((r) => r.k === 'ptr.click')).toMatchObject({ part: 'tab-close', same: true })
    const close = log.filter((r) => r.k === 'panes.close')
    expect(close).toHaveLength(1)
    expect(close[0]).toMatchObject({ tile: leafLabel(first), via: 'ptr.click:tab-close' })
  } finally {
    resetTrace()
  }
})
