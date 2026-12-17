import { afterEach, expect, test, vi } from 'vitest'
import { tiling, TYPES, untile } from './panes.testing'
import {
  clearPendingDrop,
  draftProject,
  hasPendingDrop,
  INSET_TARGET,
  isDraft,
  newDraft,
  openStandalonePayload,
  placeOrQueuePayload,
  placePayload,
  prepareStored,
  resetPanes,
  shown,
  STORAGE_KEY,
  tileLeaf,
  usePanes,
  VERSION,
} from './panes'
import { openTile, tileId } from './tiles'
import { useWebViews, webLeaf } from './web-views'
import { useEngines } from '@/link/engines'

afterEach(() => untile())
const leaves = () => usePanes.getState().leaves

test('placing splits the target on the named side and moves an already-open session instead of duplicating it', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  expect(leaves()).toEqual(['a', 'b'])
  usePanes.getState().place('a', 'c', 'top')
  expect(leaves()).toEqual(['c', 'a', 'b'])
  // `b` moves from the right of `a` to below `c`: one pane per session.
  usePanes.getState().place('c', 'b', 'bottom')
  expect(leaves()).toEqual(['c', 'b', 'a'])
  expect(usePanes.getState().focused).toBe('b')
  // Dropping on the middle replaces.
  usePanes.getState().place('a', 'd', 'center')
  expect(leaves()).toEqual(['c', 'b', 'd'])
})

test('closing gives the pane up and hands the URL a survivor when the focused chat closed', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'left')
  usePanes.getState().place('b', 'c', 'bottom')
  expect(usePanes.getState().close('a')).toBeNull() // `c` is focused; nothing to navigate
  expect(leaves()).toEqual(['b', 'c'])
  expect(usePanes.getState().close('c')).toBe('b')
  expect(leaves()).toEqual(['b'])
})

test('a route landing on a session outside the layout shows it in the focused pane', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  usePanes.getState().focus('a')
  usePanes.getState().show('z')
  expect(leaves()).toEqual(['z', 'b'])
  usePanes.getState().show('b')
  expect(leaves()).toEqual(['z', 'b'])
  expect(usePanes.getState()).toMatchObject({ focused: 'b', selected: 'b' })
})

test('a route that lands before the workspace mounts is shown once it does', () => {
  untile()
  usePanes.getState().show('r')
  tiling(['a'])
  expect(leaves()).toEqual(['r'])
  expect(usePanes.getState().focused).toBe('r')
})

test('a dropped New chat is a draft leaf until its first send swaps the created session in', () => {
  tiling(['a'])
  const d = newDraft()
  expect(isDraft(d)).toBe(true)
  expect(isDraft('a')).toBe(false)
  usePanes.getState().place('a', d, 'right')
  expect(leaves()).toEqual(['a', d])
  expect(usePanes.getState().focused).toBe(d)
  usePanes.getState().place(d, 's1', 'center')
  expect(leaves()).toEqual(['a', 's1'])
  expect(usePanes.getState().focused).toBe('s1')
})

test('closing hands the URL a real survivor, never a draft', () => {
  tiling(['a'])
  const d = newDraft()
  usePanes.getState().place('a', d, 'center')
  expect(leaves()).toEqual([d])
  usePanes.getState().place(d, 'b', 'left')
  usePanes.getState().place('b', 'c', 'top')
  usePanes.getState().focus('c')
  expect(usePanes.getState().close('c')).toBe('b')
  usePanes.getState().focus('b')
  expect(usePanes.getState().close('b')).toBeNull()
  expect(usePanes.getState().focused).toBe(d)
  expect(leaves()).toEqual([d])
})

test('New chat in a split view replaces the focused pane with a draft; a single pane leaves it to the route', () => {
  tiling(['a'])
  expect(usePanes.getState().fresh()).toBeNull()
  usePanes.getState().place('a', 'b', 'right')
  usePanes.getState().focus('a')
  const d = usePanes.getState().fresh()
  expect(isDraft(d)).toBe(true)
  expect(leaves()).toEqual([d, 'b'])
  expect(usePanes.getState().focused).toBe(d)
  // A focused draft is kept, never stacked.
  expect(usePanes.getState().fresh()).toBe(d)
  // Focused on something no longer shown: the first pane takes it.
  usePanes.getState().focus('gone')
  const e = usePanes.getState().fresh()
  expect(e).toBe(d)
})

test('a draft carries the project preset of "New chat in <project>"', () => {
  const d = newDraft('Q&A / ops')
  expect(draftProject(d)).toBe('Q&A / ops')
  expect(draftProject(newDraft())).toBeUndefined()
  expect(draftProject(newDraft(null))).toBeUndefined()
})

test('a phone shows the route chat whenever routed to one, regardless of stale/persisted leaves; without a route session it falls back to focused or first chat', () => {
  expect(shown([], null, 'a')).toBe('a')
  expect(shown([], 'stale', 'a')).toBe('a')
  const d = newDraft()
  // Routed to 'a' (/c/a): always shows 'a' even when persisted leaves hold other panes/tabs or a draft is focused.
  expect(shown(['b', 'c', tileLeaf('x')], 'c', 'a')).toBe('a')
  expect(shown(['b', d], d, 'a')).toBe('a')
  expect(shown(['b', 'c'], 'a', 'a')).toBe('a')
  expect(shown(['b', 'c'], 'gone', 'a')).toBe('a')
  expect(shown([tileLeaf('x')], tileLeaf('x'), 'a')).toBe('a')
  // Without a route session (/workspace): falls back to focused chat in leaves, else first chat leaf, else ''.
  expect(shown(['b', 'c', tileLeaf('x')], 'c', '')).toBe('c')
  expect(shown(['b', d], d, '')).toBe(d)
  expect(shown(['b', 'c'], 'gone', '')).toBe('b')
  expect(shown([tileLeaf('x')], tileLeaf('x'), '')).toBe('')
})

test('when no workspace is mounted (phone), fresh() returns null even with a stale draft leaf and resetPanes() clears mirrored leaves', () => {
  const d = newDraft()
  usePanes.setState({ ws: null, leaves: ['a', d], focused: d, selected: d })
  expect(usePanes.getState().fresh()).toBeNull()
  resetPanes()
  expect(usePanes.getState().leaves).toEqual([])
  expect(usePanes.getState().focused).toBeNull()
  expect(usePanes.getState().selected).toBeNull()
})

test('focused never holds a tile or web id: picking one only selects it; the URL stays on the chat', () => {
  const navigate = vi.fn()
  const ws = tiling(['a'], { navigate })
  const t = tileLeaf(openTile({ kind: 'jobs', host: 'a', props: {} })!)
  usePanes.getState().focus(t)
  usePanes.getState().focus(webLeaf('w'))
  expect(usePanes.getState().focused).toBe('a')
  // A Trellis focus (its tab clicked) is a user pick: selected follows, focus and the URL do not.
  ws.select(t)
  ws.focus(t)
  expect(usePanes.getState()).toMatchObject({ focused: 'a', selected: t })
  expect(navigate).not.toHaveBeenCalled()
  usePanes.getState().place('a', 'b', 'right')
  ws.focus('a')
  expect(usePanes.getState()).toMatchObject({ focused: 'a', selected: 'a' })
  ws.focus('b')
  expect(usePanes.getState()).toMatchObject({ focused: 'b', selected: 'b' })
  expect(navigate).toHaveBeenLastCalledWith('b')
})

test('a pane closed by Trellis (its tab ×) moves the URL off the focused chat and drops a closed web page', async () => {
  const navigate = vi.fn()
  const ws = tiling(['a'], { navigate })
  usePanes.getState().place('a', 'b', 'right')
  await ws.close('b')
  expect(navigate).toHaveBeenCalledWith('a')
  expect(usePanes.getState().focused).toBe('a')
  useWebViews.setState({ views: { w: { id: 'w', session: 'a', url: 'https://x.example/', title: 'x', current: 'https://x.example/', loading: false } } })
  usePanes.getState().place('a', webLeaf('w'), 'right')
  await ws.close(webLeaf('w'))
  expect(useWebViews.getState().views.w).toBeUndefined()
})

test('the layout persists on this machine: a remount restores it, tile params included', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  const id = openTile({ kind: 'note', host: 'b', key: 'd1', props: { doc: 'd1' } })!
  untile()
  const stored = JSON.parse(localStorage.getItem(STORAGE_KEY)!)
  expect(stored.version).toBe(VERSION)
  tiling([], { persisted: true })
  expect(leaves()).toEqual(['a', 'b', tileLeaf(id)])
  expect(usePanes.getState().views[tileLeaf(id)]?.params).toMatchObject({ session: 'b', props: { doc: 'd1' } })
})

test('on load, views of deleted sessions, of another engine or of web pages this window lost are dropped, each logged with why', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'gone', 'right')
  openTile({ kind: 'jobs', host: 'gone', props: {} })
  const d = newDraft()
  usePanes.getState().place('a', d, 'bottom')
  openTile({ kind: 'jobs', host: d, props: {} })
  useWebViews.setState({ views: { w: { id: 'w', session: 'a', url: 'https://x.example/', title: 'x', current: 'https://x.example/', loading: false } } })
  usePanes.getState().place('a', webLeaf('w'), 'top')
  untile()
  useWebViews.setState({ views: {} })
  const engine = useEngines.getState().active
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
  prepareStored({ engine, sessions: new Set(['a']), types: new Set(TYPES) })
  tiling([], { persisted: true })
  // The draft and its tile are kept: a draft has no session to have lost.
  expect(leaves()).toEqual(['a', d, tileLeaf(tileId('jobs', d))])
  const dropped = warn.mock.calls.filter((c) => c[0] === 'panes.restore: dropped').map((c) => c[2])
  expect(dropped).toEqual(expect.arrayContaining(['this window no longer holds its page', 'its session is gone']))
  expect(dropped).toHaveLength(3)
  warn.mockRestore()
  untile()
  prepareStored({ engine: `${engine}-other`, sessions: null, types: new Set(TYPES) })
  tiling(['fresh'], { persisted: true })
  expect(leaves()).toEqual(['fresh'])
})

test('a garbled or stale stored layout never crashes: the workspace starts from its default', () => {
  for (const raw of ['{not json', JSON.stringify({ schema: 1, version: VERSION, root: { kind: 'panel', id: 'p', views: 7 }, views: 'x' }), JSON.stringify({ schema: 1, version: VERSION - 1, root: null, views: {} })]) {
    localStorage.setItem(STORAGE_KEY, raw)
    prepareStored({ engine: useEngines.getState().active, sessions: null, types: new Set(TYPES) })
    tiling(['route'], { persisted: true })
    expect(leaves()).toEqual(['route'])
    untile()
  }
})

test('a pane framed by zoom navigation is the one at the window corner (`first`) until the layout is restored', () => {
  const ws = tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  expect(usePanes.getState().first).toBe('a')
  expect(ws.navigation.toggle('b')).toBe(true)
  expect(usePanes.getState().first).toBe('b')
  ws.navigation.toggle('b')
  expect(usePanes.getState().first).toBe('a')
})

test('startPayloadDrag + endDrag places standalone view tiles as splits and tabs without a chat owner', () => {
  const ws = tiling(['a'])
  const paneEl = document.createElement('div')
  paneEl.dataset.pane = 'a'
  paneEl.getBoundingClientRect = () => ({ left: 0, top: 0, width: 400, height: 400, right: 400, bottom: 400, x: 0, y: 0, toJSON() {} })
  document.body.appendChild(paneEl)
  const prevFromPoint = document.elementFromPoint
  document.elementFromPoint = () => paneEl
  try {
    // Drop on right edge band (x = 380 -> fx = 0.95 -> 'right')
    usePanes.getState().startPayloadDrag({ kind: 'view', path: '/tasks', title: 'Tasks' }, 'Tasks', 0, 0)
    usePanes.getState().moveDrag(380, 200)
    expect(usePanes.getState().drag?.target?.edge).toBe('right')
    const tasksLeaf = usePanes.getState().endDrag(true)
    expect(tasksLeaf).toBe(tileLeaf(tileId('view', '', '/tasks')))
    expect(leaves()).toEqual(['a', tasksLeaf!])
    expect(ws.view('a')!.panelId).not.toBe(ws.view(tasksLeaf!)!.panelId)
    // Focused stays on the chat leaf; standalone view has empty session owner.
    expect(usePanes.getState().focused).toBe('a')
    expect(usePanes.getState().views[tasksLeaf!]?.params).toMatchObject({ session: '', props: { path: '/tasks', title: 'Tasks' } })

    // Drop a second view onto the center of 'a' (x = 200, y = 200 -> 'tab')
    usePanes.getState().startPayloadDrag({ kind: 'view', path: '/costs', title: 'Costs' }, 'Costs', 0, 0)
    usePanes.getState().moveDrag(200, 200)
    expect(usePanes.getState().drag?.target?.edge).toBe('tab')
    const costsLeaf = usePanes.getState().endDrag(true)
    expect(costsLeaf).toBe(tileLeaf(tileId('view', '', '/costs')))
    expect(ws.view(costsLeaf!)!.panelId).toBe(ws.view('a')!.panelId)
  } finally {
    document.elementFromPoint = prevFromPoint
    paneEl.remove()
  }
})

test('dragging a view while ws is null targets the inset, queues pendingDrop, and flushes on attachWorkspace', () => {
  untile()
  const inset = document.createElement('main')
  inset.setAttribute('data-slot', 'sidebar-inset')
  inset.getBoundingClientRect = () => ({ left: 0, top: 0, width: 800, height: 600, right: 800, bottom: 600, x: 0, y: 0, toJSON() {} })
  document.body.appendChild(inset)
  const prevFromPoint = document.elementFromPoint
  document.elementFromPoint = () => inset
  try {
    usePanes.getState().startPayloadDrag({ kind: 'view', path: '/notebooks', title: 'Notebooks' }, 'Notebooks', 0, 0)
    usePanes.getState().moveDrag(760, 300)
    expect(usePanes.getState().drag?.target).toMatchObject({ session: INSET_TARGET, edge: 'right' })
    const dropped = usePanes.getState().endDrag(true)
    expect(dropped).toBe(tileLeaf(tileId('view', '', '/notebooks')))
    expect(hasPendingDrop()).toBe(true)

    // Mounting the workspace flushes pendingDrop beside the chat.
    const ws = tiling(['a'])
    expect(hasPendingDrop()).toBe(false)
    expect(leaves()).toEqual(['a', dropped!])
    expect(ws.view(dropped!)!.panelId).not.toBe(ws.view('a')!.panelId)
  } finally {
    document.elementFromPoint = prevFromPoint
    inset.remove()
  }
})

test('prepareStored preserves standalone tile:view panes across reloads while pruning dead session panes', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'dead', 'right')
  openTile({ kind: 'jobs', host: 'dead', props: {} })
  placePayload('a', { kind: 'view', path: '/tasks', title: 'Tasks' }, 'right')
  const viewLeaf = tileLeaf(tileId('view', '', '/tasks'))
  untile()

  const engine = useEngines.getState().active
  prepareStored({ engine, sessions: new Set(['a']), types: new Set(TYPES) })
  tiling([], { persisted: true })
  expect(leaves()).toEqual(['a', viewLeaf])
  expect(usePanes.getState().views[viewLeaf]?.params).toMatchObject({ session: '', props: { path: '/tasks', title: 'Tasks' } })
})

test('startDeferredDrag + endDeferredDrag returns split, tab, null on cancel, and INSET_TARGET without touching layout', () => {
  tiling(['a'])
  const paneEl = document.createElement('div')
  paneEl.dataset.pane = 'a'
  paneEl.getBoundingClientRect = () => ({ left: 0, top: 0, width: 400, height: 400, right: 400, bottom: 400, x: 0, y: 0, toJSON() {} })
  document.body.appendChild(paneEl)
  const inset = document.createElement('main')
  inset.setAttribute('data-slot', 'sidebar-inset')
  inset.getBoundingClientRect = () => ({ left: 0, top: 0, width: 800, height: 600, right: 800, bottom: 600, x: 0, y: 0, toJSON() {} })
  document.body.appendChild(inset)
  const prevFromPoint = document.elementFromPoint
  try {
    document.elementFromPoint = () => paneEl
    // Split edge drop
    usePanes.getState().startDeferredDrag('New terminal', 0, 0)
    expect(document.body.classList.contains('select-none')).toBe(true)
    usePanes.getState().moveDrag(380, 200)
    expect(usePanes.getState().endDeferredDrag(true)).toEqual({ target: 'a', edge: 'right' })
    expect(usePanes.getState().drag).toBeNull()
    expect(document.body.classList.contains('select-none')).toBe(false)
    expect(leaves()).toEqual(['a'])

    // Center tab drop
    usePanes.getState().startDeferredDrag('New note', 0, 0)
    usePanes.getState().moveDrag(200, 200)
    expect(usePanes.getState().endDeferredDrag(true)).toEqual({ target: 'a', edge: 'tab' })

    // Cancel clears drag and returns null
    usePanes.getState().startDeferredDrag('New task', 0, 0)
    usePanes.getState().moveDrag(380, 200)
    expect(usePanes.getState().endDeferredDrag(false)).toBeNull()
    expect(usePanes.getState().drag).toBeNull()
    expect(document.body.classList.contains('select-none')).toBe(false)

    // Inset target when ws === null
    untile()
    document.elementFromPoint = () => inset
    usePanes.getState().startDeferredDrag('New terminal', 0, 0)
    usePanes.getState().moveDrag(40, 300)
    expect(usePanes.getState().endDeferredDrag(true)).toEqual({ target: INSET_TARGET, edge: 'left' })
  } finally {
    document.elementFromPoint = prevFromPoint
    paneEl.remove()
    inset.remove()
  }
})

test('openStandalonePayload groups tiles of the same kind as sibling tabs, tabs onto selected frame, and selects leaf', () => {
  const ws = tiling(['a'])
  const t1 = openStandalonePayload({ kind: 'view', path: '/terminal/e1/term-1', title: 'mac terminal' })!
  expect(leaves()).toEqual(['a', t1])
  expect(usePanes.getState().selected).toBe(t1)
  expect(ws.view(t1)!.panelId).not.toBe(ws.view('a')!.panelId)

  // Even when the chat is re-selected, a second terminal groups into the existing view panel as a sibling tab.
  usePanes.getState().select('a')
  const t2 = openStandalonePayload({ kind: 'view', path: '/terminal/e1/term-2', title: 'mac terminal' })!
  expect(ws.view(t2)!.panelId).toBe(ws.view(t1)!.panelId)
  expect(usePanes.getState().selected).toBe(t2)

  // With a frame selected, a standalone tile of a different kind joins that frame's panel as a tab.
  const n1 = openStandalonePayload({ kind: 'tile', tileKind: 'note', key: 'doc-1', props: { doc: 'doc-1', isNew: true }, title: 'Note 1' })!
  expect(ws.view(n1)!.panelId).toBe(ws.view(t2)!.panelId)
  expect(usePanes.getState().selected).toBe(n1)

  // With chat selected, another note still groups with the existing note panel (via groupView).
  usePanes.getState().select('a')
  const n2 = openStandalonePayload({ kind: 'tile', tileKind: 'note', key: 'doc-2', props: { doc: 'doc-2', isNew: true }, title: 'Note 2' })!
  expect(ws.view(n2)!.panelId).toBe(ws.view(n1)!.panelId)
  expect(usePanes.getState().selected).toBe(n2)

  // Re-opening an already-open payload reveals and selects it without duplicating.
  expect(openStandalonePayload({ kind: 'view', path: '/terminal/e1/term-1', title: 'mac terminal' })).toBe(t1)
  expect(usePanes.getState().selected).toBe(t1)
})

test('placeOrQueuePayload places immediately when ws is mounted, queues with select: true on ws === null, and flushes on attachWorkspace', () => {
  const ws1 = tiling(['a'])
  const r1 = placeOrQueuePayload(
    { kind: 'tile', tileKind: 'new-task', key: 'k1', props: { project: 'alpha' }, title: 'New task' },
    { target: 'a', edge: 'bottom' },
    { select: true },
  )
  expect(r1.placed).toBe(true)
  expect(leaves()).toEqual(['a', r1.leaf])
  expect(ws1.view(r1.leaf)!.panelId).not.toBe(ws1.view('a')!.panelId)
  expect(usePanes.getState().selected).toBe(r1.leaf)

  // When ws === null, queues pendingDrop with select: true and flushes + selects on attachWorkspace.
  untile()
  const r2 = placeOrQueuePayload(
    { kind: 'view', path: '/terminal/e1/term-9', title: 'Term 9' },
    { target: INSET_TARGET, edge: 'right' },
    { select: true },
  )
  expect(r2.placed).toBe(false)
  expect(hasPendingDrop()).toBe(true)

  const ws2 = tiling(['a'])
  expect(hasPendingDrop()).toBe(false)
  expect(leaves()).toEqual(['a', r2.leaf])
  expect(ws2.view(r2.leaf)!.panelId).not.toBe(ws2.view('a')!.panelId)
  expect(usePanes.getState().selected).toBe(r2.leaf)

  // clearPendingDrop cancels a queued drop before attachWorkspace.
  untile()
  placeOrQueuePayload(
    { kind: 'view', path: '/terminal/e1/term-10', title: 'Term 10' },
    { target: INSET_TARGET, edge: 'left' },
    { select: true },
  )
  expect(hasPendingDrop()).toBe(true)
  clearPendingDrop()
  expect(hasPendingDrop()).toBe(false)
})
