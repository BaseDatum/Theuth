// The chat shows no keyboard-shortcut hints (no key-caps, no "↵ send" / "⌘1" / "⌘`" / hint lines), while the shortcuts
// themselves keep working. Drives the real Composer, NextSteps, the empty-space pane, QueuedChips and InlinePicker.
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, createRef, type ReactNode } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, expect, type Mock, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { SidebarProvider } from '@/components/ui/sidebar'
import { EMPTY, NO_PICK, useDraftTarget, useDrafts } from '@/lib/drafts'
import { useHotkeys } from '@/lib/hotkeys'
import { hydrateWorkspaces, STORAGE_KEY, usePanes, WORKSPACE_LAYOUTS_V2_KEY, WORKSPACES_STORAGE_KEY } from '@/lib/panes'
import { untile } from '@/lib/panes.testing'
import type * as Rpc from '@/lib/rpc'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { Composer } from './Composer'
import { InlinePicker } from './InlinePicker'
import { NextSteps, useNextPick } from './NextSteps'
import { Panes } from './Panes'
import { QueuedChips } from './QueuedChips'
import { modelRequirements } from './requirements'
import { FRESH } from './slash'

const h0 = vi.hoisted(() => {
  const calls = { send_input: vi.fn(), steer: vi.fn(), list_models: vi.fn() }
  const rest = new Map<string, Mock>()
  const api = new Proxy(calls as Record<string, Mock>, {
    get: (t, k: string) => {
      if (k in t) return t[k]
      if (!rest.has(k)) rest.set(k, vi.fn(async () => (k.startsWith('list_') ? [] : null)))
      return rest.get(k)
    },
  })
  return { calls, api, navigate: vi.fn() }
})
const api = h0.calls
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn().mockResolvedValue(1) }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => h0.api }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => false }))
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => h0.navigate, useRouterState: () => '/' }))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { success: vi.fn(), warning: vi.fn(), error: vi.fn(), message: vi.fn() }) }))
vi.mock('@/lib/speech', async (original) => ({ ...(await original<object>()), useVoice: () => false, release: async () => undefined }))

window.HTMLElement.prototype.scrollIntoView = () => {}

const SESSION = 's1'
const ITEMS = ['Add a test for the empty case', 'Show me the diff']
/** Every string a removed hint showed (Composer pickers, next steps, pane header + switcher, queued chip). */
const HINTS = ['↵ send', '⌘`', 'Ctrl+`', '⌘1', 'Ctrl+1', '⏎ attach', '⏎ / ⇥ select', 'Esc dismiss', '↑↓ navigate', 'to interrupt']
const roots: Root[] = []
const hosts: HTMLElement[] = []

const qc = () => new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } })
async function mount(node: ReactNode) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  roots.push(root)
  hosts.push(host)
  await act(async () => root.render(h(QueryClientProvider, { client: qc() }, h(SidebarProvider, null, h(TooltipProvider, null, node)))))
  return host
}
/** No key-cap element and none of the removed hint strings anywhere in the rendered text. */
function expectNoHints(host: Element) {
  expect(host.querySelectorAll('kbd')).toHaveLength(0)
  for (const hint of HINTS) expect(host.textContent ?? '').not.toContain(hint)
}
const key = (el: Element, init: KeyboardEventInit) => {
  const e = new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init })
  act(() => void el.dispatchEvent(e))
  return e
}

const platform = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform')
beforeEach(() => {
  // Trellis registers its listeners with an AbortSignal: jsdom's own, not Node's.
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  Object.defineProperty(navigator, 'platform', { configurable: true, value: 'MacIntel' })
  localStorage.clear()
  useDrafts.setState({ by: { '': EMPTY, [SESSION]: EMPTY }, edits: {}, pick: NO_PICK, settings: {}, opening: null })
  useDraftTarget.getState().set({ engine: null, cwd: null, reuse: null })
  useSessions.setState({ sessions: {} })
  useSessions.getState().loadHistory(SESSION, { ...FRESH }, 'replace')
  for (const f of Object.values(api)) f.mockReset().mockResolvedValue(null)
  api.list_models.mockResolvedValue([])
  api.send_input.mockResolvedValue(SESSION)
  hydrateWorkspaces()
  const methods = [...modelRequirements.methods, 'list_sessions', 'list_skills', 'subscribe_topics', 'unsubscribe_topics']
  const document = {
    methods: methods.map((name) => ({ name, params: [], result: {} })),
    'x-theuth': { subscriptions: [{ subscribe: 'subscribe_topics', unsubscribe: 'unsubscribe_topics', notification: 'subscribe_topics' }], events: [{ topic: 'agent.events', version: 1 }] },
  } as never
  useConnection.setState({
    state: 'open',
    discovery: { phase: 'ready', capabilities: null, document, unavailable: new Set() },
    info: { default_model: 'm', default_effort: null, favorite_models: [] } as unknown as Info,
  })
})
afterEach(() => {
  for (const r of roots.splice(0)) act(() => r.unmount())
  for (const el of hosts.splice(0)) el.remove()
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  document.body.innerHTML = ''
  if (platform) Object.defineProperty(navigator, 'platform', platform)
})

// ── no hints ────────────────────────────────────────────────────────────────────────────────────────────────────────

test('Composer: no key-cap and no shortcut hint line around the box, idle or with a queued steer', async () => {
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  expect(host.querySelector('textarea')).not.toBeNull()
  expectNoHints(host)
  // Mid-turn with a queued steer: the chip no longer spells the interject chord.
  await act(async () => useSessions.getState().loadHistory(SESSION, { ...FRESH, running: true, queued: [{ id: 'q1', text: 'and this' }] }, 'replace'))
  expectNoHints(host)
})

test('QueuedChips: the last chip says "queued", not which chord interrupts', async () => {
  useSessions.getState().loadHistory(SESSION, { ...FRESH, running: true, queued: [{ id: 'q1', text: 'and this' }] }, 'replace')
  const host = await mount(h(QueuedChips, { session: SESSION, onEdit: () => undefined }))
  expect(host.textContent).toContain('and this')
  expect(host.textContent).toContain('queued')
  expectNoHints(host)
})

test('NextSteps: rows show their text only, no "↵ send" key-cap on hover or focus', async () => {
  const host = await mount(h(NextSteps, { items: ITEMS, onPick: () => undefined }))
  const rows = [...host.querySelectorAll<HTMLButtonElement>('[data-next-step]')]
  expect(rows).toHaveLength(2)
  act(() => rows[0]!.focus())
  act(() => void rows[0]!.dispatchEvent(new MouseEvent('mouseover', { bubbles: true })))
  expectNoHints(host)
  expect(rows.map((r) => r.textContent)).toEqual(ITEMS)
  expect(renderToStaticMarkup(h(NextSteps, { items: ITEMS, onPick: () => undefined, roomy: true }))).not.toContain('kbd')
})

test('empty space pane: neither the space number key-cap nor the switcher chord next to "Switch space"', async () => {
  const host = await mount(h(Panes, { session: null, kinds: [], render: () => null }))
  const empty = host.querySelector('[data-empty-workspace]')!
  expect(empty).not.toBeNull()
  expect(empty.textContent).toContain('Switch space')
  expectNoHints(host)
  expect([...empty.querySelectorAll('button')].find((b) => b.textContent === 'Switch space')!.textContent).toBe('Switch space')
})

test('InlinePicker (the @ / $ / & list above the box): no navigation hint footer', async () => {
  const items = [{ id: 'a', label: 'alpha' }, { id: 'b', label: 'beta' }] as never
  const host = await mount(h(InlinePicker, { open: true, label: 'Mentions', heading: 'Notes', items, anchor: createRef<HTMLElement>(), onPick: () => undefined, onClose: () => undefined }))
  expectNoHints(document.body)
  expect(host).toBeDefined()
})

// ── the shortcuts still work ───────────────────────────────────────────────────────────────────────────────────────

test('shortcut still works: Enter sends the box; Shift+Enter is left to the textarea to break the line, nothing is sent', async () => {
  const host = await mount(h(Composer, { session: SESSION, pane: null }))
  const box = host.querySelector('textarea')!
  await act(async () => useDrafts.getState().setText(SESSION, 'line one'))

  const shift = key(box, { key: 'Enter', code: 'Enter', shiftKey: true })
  // Not intercepted: the browser's own Enter-in-a-textarea inserts the newline.
  expect(shift.defaultPrevented).toBe(false)
  expect(api.send_input).not.toHaveBeenCalled()

  const enter = key(box, { key: 'Enter', code: 'Enter' })
  expect(enter.defaultPrevented).toBe(true)
  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(1))
  expect(api.send_input.mock.calls[0]!.slice(0, 2)).toEqual([SESSION, 'line one'])
})

test('shortcut still works: picking a next step (the row Enter activates) sends it through the Composer', async () => {
  const host = await mount(h('div', null, h(NextSteps, { items: ITEMS, onPick: (t: string) => useNextPick.getState().pick(SESSION, t) }), h(Composer, { session: SESSION, pane: null })))
  await act(async () => void host.querySelector<HTMLButtonElement>(`[data-next-step="${ITEMS[1]}"]`)!.click())
  await vi.waitFor(() => expect(api.send_input).toHaveBeenCalledTimes(1))
  expect(api.send_input.mock.calls[0]!.slice(0, 2)).toEqual([SESSION, ITEMS[1]])
})

test('shortcut still works: ⌘1…⌘9 switch space and ⌘` opens the switcher', async () => {
  function Hotkeys() {
    useHotkeys()
    return null
  }
  const host = await mount(h('div', null, h(Hotkeys), h(Panes, { session: null, kinds: [], render: () => null })))
  const switched = vi.fn()
  const switcher = vi.fn()
  const onSwitch = (e: Event) => switched((e as CustomEvent<{ index: number }>).detail.index)
  window.addEventListener('theuth:switch-workspace', onSwitch)
  window.addEventListener('theuth:workspace-switcher', switcher)
  try {
    const target = host.querySelector('[data-empty-workspace]')!
    expect(key(target, { code: 'Digit2', key: '2', metaKey: true }).defaultPrevented).toBe(true)
    expect(switched).toHaveBeenCalledExactlyOnceWith(1)
    expect(key(target, { code: 'Backquote', key: '`', metaKey: true }).defaultPrevented).toBe(true)
    expect(switcher).toHaveBeenCalledTimes(1)
    // The pane's own "Switch space" button still opens it.
    const click = vi.fn()
    window.addEventListener('theuth:workspace-switcher', click)
    await act(async () => void [...host.querySelectorAll('button')].find((b) => b.textContent?.startsWith('Switch space'))!.click())
    expect(click).toHaveBeenCalledTimes(1)
    window.removeEventListener('theuth:workspace-switcher', click)
  } finally {
    window.removeEventListener('theuth:switch-workspace', onSwitch)
    window.removeEventListener('theuth:workspace-switcher', switcher)
  }
  expect(usePanes.getState().workspaces.length).toBeGreaterThan(0)
})
