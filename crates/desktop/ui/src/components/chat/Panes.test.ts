import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { TileFrame } from '@/components/tiles/TileFrame'
import { SidebarProvider } from '@/components/ui/sidebar'
import {
  hydrateWorkspaces,
  isDraft,
  newDraft,
  placePayload,
  STORAGE_KEY,
  tileLeaf,
  usePanes,
  useRoutedPane,
  WORKSPACE_LAYOUTS_V2_KEY,
  WORKSPACES_STORAGE_KEY,
} from '@/lib/panes'
import { rememberProject } from '@/lib/lens'
import { untile } from '@/lib/panes.testing'
import { closeTile, openTile, tileId } from '@/lib/tiles'
import { Panes } from './Panes'

const navigate = vi.hoisted(() => vi.fn())
vi.mock('@tanstack/react-router', async (original) => ({ ...(await original<object>()), useNavigate: () => navigate }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<object>()), useQuerySupport: () => false }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<object>()), useApi: () => ({}) }))
vi.mock('@/lib/hotkeys', async (original) => ({ ...(await original<object>()), isMacDesktop: () => true }))

const mounts: Record<string, number> = {}
/** A pane body: counts its mounts; a tile draws the real `TileFrame` (its header is the drag handle). */
function Probe({ id }: { id: string }) {
  useEffect(() => {
    mounts[id] = (mounts[id] ?? 0) + 1
  }, [id])
  const body = h('div', { 'data-body': id }, id, h('button', { type: 'button' }, 'Show'))
  return id.startsWith('tile:') ? h(TileFrame, { title: id, onClose: () => undefined, children: body }) : body
}

beforeEach(() => {
  Object.assign(globalThis, { AbortController: window.AbortController, AbortSignal: window.AbortSignal })
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
  for (const k of Object.keys(mounts)) delete mounts[k]
  navigate.mockClear()
})
afterEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  document.body.innerHTML = ''
})

const mount = async (session: string | null, kinds: readonly string[] = ['jobs', 'prompt', 'view']) => {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const tree = (s: string | null) =>
    h(QueryClientProvider, { client: new QueryClient() }, h(SidebarProvider, null, h(Panes, { session: s, kinds, render: (id: string) => h(Probe, { id }) })))
  await act(async () => root.render(tree(session)))
  return { host, root, pane: (leaf: string) => host.querySelector<HTMLElement>(`[data-pane="${leaf}"]`)! }
}
const press = (el: Element) => el.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true, button: 0 }))

test('opening, moving, docking and closing panes never remounts another; every leaf kind is a Trellis view', async () => {
  const { root } = await mount('a')
  expect(usePanes.getState().leaves).toEqual(['a'])
  const jobs = tileLeaf(tileId('jobs', 'a'))
  const prompt = tileLeaf(tileId('prompt', 'a'))
  await act(async () => void openTile({ kind: 'jobs', host: 'a', props: {} }))
  await act(async () => void openTile({ kind: 'prompt', host: 'a', props: {} }))
  expect(usePanes.getState().leaves).toEqual(['a', jobs, prompt])
  const ws = usePanes.getState().ws!
  for (const edge of ['left', 'top', 'right', 'bottom'] as const) await act(async () => ws.dock(prompt, { beside: ws.view('a')!.panelId, edge }))
  await act(async () => ws.dock(jobs, { into: ws.view(prompt)!.panelId }))
  await act(async () => usePanes.getState().place('a', 'b', 'right'))
  await act(async () => closeTile(tileId('jobs', 'a')))
  expect(usePanes.getState().leaves).toEqual(expect.arrayContaining(['a', 'b', prompt]))
  expect(mounts).toEqual({ a: 1, b: 1, [jobs]: 1, [prompt]: 1 })
  await act(async () => root.unmount())
})

test('a press selects a tile without touching focus or the URL; a control pressed in a chat keeps the tile selected', async () => {
  const { root, pane } = await mount('a')
  const jobs = tileLeaf(tileId('jobs', 'a'))
  await act(async () => void openTile({ kind: 'jobs', host: 'a', props: {} }))
  await act(async () => {
    usePanes.getState().place('a', 'b', 'bottom')
    usePanes.getState().focus('a')
  })
  navigate.mockClear()
  await act(async () => press(pane(jobs).querySelector('[data-body]')!))
  expect(usePanes.getState()).toMatchObject({ focused: 'a', selected: jobs })
  expect(pane(jobs).className).not.toContain('opacity-80')
  expect(pane('a').className).toContain('opacity-80')
  // "Show" in another chat: the tile stays selected, so what it opens takes the tile's pane.
  await act(async () => press(pane('b').querySelector('button')!))
  expect(usePanes.getState()).toMatchObject({ focused: 'a', selected: jobs })
  await act(async () => void openTile({ kind: 'prompt', host: 'b', props: {} }))
  // The new surface joins the tile's panel (right of the a/b column) as a tab; the tile stays open.
  const prompt = tileLeaf(tileId('prompt', 'b'))
  expect(usePanes.getState().leaves).toEqual(['a', 'b', jobs, prompt])
  const ws = usePanes.getState().ws!
  expect(ws.view(prompt)!.panelId).toBe(ws.view(jobs)!.panelId)
  expect(navigate).not.toHaveBeenCalled()
  // A press on a chat's body selects and focuses it, and moves the URL there.
  await act(async () => press(pane('b').querySelector('[data-body]')!))
  expect(usePanes.getState()).toMatchObject({ focused: 'b', selected: 'b' })
  expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'b' } })
  await act(async () => root.unmount())
})

test("beside other panes a tile header is no window drag region and hands its press to the view's Trellis tab; alone it moves the window", async () => {
  const { root, pane } = await mount('a')
  const jobs = tileLeaf(tileId('jobs', 'a'))
  await act(async () => void openTile({ kind: 'jobs', host: 'a', props: {} }))
  const header = pane(jobs).querySelector<HTMLElement>('header')!
  expect(header.hasAttribute('data-tauri-drag-region')).toBe(false)
  const tab = [...document.querySelectorAll<HTMLElement>('[data-trellis-part="tab"]')].find((t) => t.dataset.view === jobs)!
  const pressed = vi.fn()
  tab.addEventListener('pointerdown', pressed)
  await act(async () => press(header.querySelector('span')!))
  expect(pressed).toHaveBeenCalledOnce()
  // A press on a header control stays the control's.
  await act(async () => press(header.querySelector('button')!))
  expect(pressed).toHaveBeenCalledOnce()
  await act(async () => usePanes.getState().close('a'))
  expect(usePanes.getState().leaves).toEqual([jobs])
  expect(header.hasAttribute('data-tauri-drag-region')).toBe(true)
  await act(async () => root.unmount())
})

test('the layout survives the panes unmounting (another page) and a sidebar drop on a tile’s centre joins it as a tab', async () => {
  const first = await mount('a')
  await act(async () => void openTile({ kind: 'jobs', host: 'a', props: {} }))
  await act(async () => first.root.unmount())
  const { root, pane } = await mount('a')
  const jobs = tileLeaf(tileId('jobs', 'a'))
  expect(usePanes.getState().leaves).toEqual(['a', jobs])
  pane(jobs).getBoundingClientRect = () => ({ left: 0, top: 0, width: 400, height: 400, right: 400, bottom: 400, x: 0, y: 0, toJSON() {} })
  document.elementFromPoint = () => pane(jobs)
  await act(async () => {
    usePanes.getState().startDrag('b', 'B', 0, 0)
    usePanes.getState().moveDrag(200, 200)
  })
  expect(usePanes.getState().drag?.target?.edge).toBe('tab')
  await act(async () => void usePanes.getState().endDrag(true))
  expect(usePanes.getState().leaves).toEqual(['a', jobs, 'b'])
  expect(usePanes.getState().ws!.view('b')!.panelId).toBe(usePanes.getState().ws!.view(jobs)!.panelId)
  // Once per page mount; the drop mounts only `b`.
  expect(mounts).toEqual({ a: 2, [jobs]: 2, b: 1 })
  await act(async () => root.unmount())
})

test('mount-time sync does not clobber theuth.workspaces when theuth.panes is missing or corrupted', async () => {
  const first = await mount('a')
  await act(async () => usePanes.getState().place('a', 'b', 'right'))
  expect(usePanes.getState().leaves).toEqual(['a', 'b'])
  await act(async () => first.root.unmount())

  // Delete theuth.panes while theuth.workspaces still has Main [a, b].
  localStorage.removeItem(STORAGE_KEY)
  hydrateWorkspaces()
  const second = await mount('a')
  expect(usePanes.getState().leaves).toEqual(['a', 'b'])
  await act(async () => second.root.unmount())

  // Corrupt theuth.panes right before mounting (without re-hydrating): theuth.workspaces still wins.
  localStorage.setItem(STORAGE_KEY, '{corrupt json')
  const third = await mount('a')
  expect(usePanes.getState().leaves).toEqual(['a', 'b'])
  await act(async () => third.root.unmount())
})

test('route transitions between /c/$session and /workspace preserve both workspaces exactly', async () => {
  const tasksLeaf = tileLeaf(tileId('view', '', '/tasks'))
  const costsLeaf = tileLeaf(tileId('view', '', '/costs'))

  const mainMount = await mount('a')
  await act(async () => void placePayload('a', { kind: 'view', path: '/tasks', title: 'Tasks' }, 'right'))
  expect(usePanes.getState().leaves).toEqual(['a', tasksLeaf])

  // Create a view-only second workspace and transition from /c/a to /workspace (unmount + remount with session=null).
  let reviewId = ''
  await act(async () => {
    reviewId = usePanes.getState().createWorkspace('Review').id
    placePayload('', { kind: 'view', path: '/costs', title: 'Costs' }, 'right')
  })
  expect(usePanes.getState().leaves).toEqual([costsLeaf])
  await act(async () => mainMount.root.unmount())

  const reviewMount = await mount(null)
  expect(usePanes.getState().leaves).toEqual([costsLeaf])

  // Switch back to Main and transition from /workspace to /c/a.
  await act(async () => void usePanes.getState().switchWorkspaceByIndex(0))
  await act(async () => reviewMount.root.unmount())

  const backMain = await mount('a')
  expect(usePanes.getState().leaves).toEqual(['a', tasksLeaf])

  // Switch back to Review and transition from /c/a to /workspace again.
  await act(async () => void usePanes.getState().switchWorkspace(reviewId))
  await act(async () => backMain.root.unmount())

  const backReview = await mount(null)
  expect(usePanes.getState().leaves).toEqual([costsLeaf])
  await act(async () => backReview.root.unmount())
})

test('EmptyWorkspace "+ New chat" places a draft pane when a Trellis workspace is mounted', async () => {
  const { host, root } = await mount(null)
  expect(usePanes.getState().leaves).toEqual([])
  const newChatBtn = [...host.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.includes('New chat'))!
  expect(newChatBtn).toBeDefined()
  await act(async () => newChatBtn.click())
  expect(usePanes.getState().leaves).toHaveLength(1)
  expect(isDraft(usePanes.getState().leaves[0])).toBe(true)
  expect(navigate).not.toHaveBeenCalled()
  await act(async () => root.unmount())
})

function stubPhoneMatchMedia() {
  const prev = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: query.includes('max-width: 767px') || query.includes('pointer: coarse'),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  return () => {
    window.matchMedia = prev
  }
}

test('on phone (isMobile): switching chats always renders the routed chat full screen even when persisted/mirrored layout holds other panes or tabs', async () => {
  // Seed a persisted multi-pane/tabbed desktop/landscape layout: ['a', 'b'] with 'a' focused,
  // then unmount (crossing into phone portrait leaves ws === null while leaves keeps ['a', 'b']).
  const desktop = await mount('a')
  await act(async () => usePanes.getState().place('a', 'b', 'tab'))
  await act(async () => usePanes.getState().focus('a'))
  expect(usePanes.getState().leaves).toEqual(['a', 'b'])
  await act(async () => desktop.root.unmount())
  expect(usePanes.getState().ws).toBeNull()
  expect(usePanes.getState().leaves).toEqual(['a', 'b'])

  const restoreMedia = stubPhoneMatchMedia()
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient()
  function RoutedPhonePanes({ session }: { session: string }) {
    useRoutedPane(session)
    return h(Panes, { session, kinds: ['jobs', 'prompt', 'view'], render: (id: string) => h(Probe, { id }) })
  }
  const renderPhone = (session: string) =>
    act(async () =>
      root.render(
        h(QueryClientProvider, { client: qc }, h(SidebarProvider, null, h(RoutedPhonePanes, { session }))),
      ),
    )

  try {
    await renderPhone('a')
    expect(host.querySelector('[data-pane="a"]')).not.toBeNull()

    // Tap chat 'b' (already in a non-visible tab of the persisted layout) -> visible pane shows 'b'.
    await renderPhone('b')
    expect(host.querySelector('[data-pane="b"]')).not.toBeNull()
    expect(host.querySelector('[data-pane="a"]')).toBeNull()

    // Tap chat 'c' (not in the persisted layout's leaves at all) -> visible pane must switch to 'c',
    // NOT stay stuck on or snap back to 'a' (all[0]).
    await renderPhone('c')
    expect(host.querySelector('[data-pane="c"]')).not.toBeNull()
    expect(host.querySelector('[data-pane="a"]')).toBeNull()
    expect(host.querySelector('[data-pane="b"]')).toBeNull()

    // Even if a draft or other pane was focused while the route stayed on 'a', phone renders 'a'.
    const draft = newDraft()
    await act(async () => {
      usePanes.setState({ leaves: ['a', draft], focused: draft, selected: draft })
    })
    await renderPhone('a')
    expect(host.querySelector('[data-pane="a"]')).not.toBeNull()
    expect(host.querySelector(`[data-pane="${draft}"]`)).toBeNull()
  } finally {
    await act(async () => root.unmount())
    host.remove()
    restoreMedia()
  }
})

test('EmptyWorkspace shows project multi-select when a custom space has 0 projects, and "New chat in <last project>" when it has projects', async () => {
  const emptySpace = usePanes.getState().createWorkspace('Client A', { projects: [], activate: true })
  const first = await mount(null)
  expect(first.host.querySelector('[data-project-multi-select]')).not.toBeNull()
  expect(first.host.textContent).toContain('Choose projects for Client A')
  await act(async () => first.root.unmount())

  // Space with projects + remembered last project shows "New chat in <last project>".
  const scopedSpace = usePanes.getState().createWorkspace('Client B', { projects: ['alpha', 'beta'], activate: true })
  rememberProject(scopedSpace.id, 'beta')
  const second = await mount(null)
  expect(second.host.querySelector('[data-project-multi-select]')).toBeNull()
  const btn = [...second.host.querySelectorAll<HTMLButtonElement>('button')].find((b) =>
    b.textContent?.includes('New chat in beta'),
  )!
  expect(btn).toBeDefined()
  await act(async () => btn.click())
  expect(usePanes.getState().leaves).toHaveLength(1)
  expect(usePanes.getState().leaves[0]).toContain('project=beta')
  expect(emptySpace.id).not.toBe(scopedSpace.id)
  await act(async () => second.root.unmount())
})
