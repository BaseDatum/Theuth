import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useEngines } from '@/link/engines'
import { navigateToWorkspace } from '@/components/chat/Panes'
import {
  applyLayoutOp,
  DEFAULT_WORKSPACE_ID,
  DEFAULT_WORKSPACE_NAME,
  hydrateWorkspaces,
  nextWorkspaceName,
  normalizeWorkspaceColor,
  onPaneClosed,
  placePayload,
  prepareStored,
  STORAGE_KEY,
  tileLeaf,
  usePanes,
  VERSION,
  WORKSPACE_COLORS,
  WORKSPACES_STORAGE_KEY,
  workspaceChatLeaves,
  workspaceColorClass,
  workspacePaneCount,
} from './panes'
import { PROJECT_COLOR_KEYS } from './project-style'
import { tiling, TYPES, untile } from './panes.testing'
import { closeAllTiles, openTile, tileId } from './tiles'
import { useWebViews, webLeaf } from './web-views'

const leaves = () => usePanes.getState().leaves

beforeEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  hydrateWorkspaces()
})

afterEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
})

test('migrates existing saved layout from theuth.panes into a first workspace named "Main"', () => {
  // Seed a legacy layout via Trellis, then remove theuth.workspaces so we simulate upgrading from single-layout.
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  const noteId = openTile({ kind: 'note', host: 'b', key: 'n1', props: { doc: 'n1' } })!
  untile()
  const legacyRaw = localStorage.getItem(STORAGE_KEY)
  expect(legacyRaw).toBeTruthy()

  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  const loaded = hydrateWorkspaces()

  expect(loaded.activeId).toBe(DEFAULT_WORKSPACE_ID)
  expect(loaded.workspaces).toHaveLength(1)
  expect(loaded.workspaces[0]!.name).toBe(DEFAULT_WORKSPACE_NAME)
  expect(loaded.workspaces[0]!.layout).not.toBeNull()
  expect(Object.keys(loaded.workspaces[0]!.layout!.views)).toEqual(
    expect.arrayContaining(['a', 'b', tileLeaf(noteId)]),
  )

  // Persisted under WORKSPACES_STORAGE_KEY so subsequent boots keep it.
  const persisted = JSON.parse(localStorage.getItem(WORKSPACES_STORAGE_KEY)!)
  expect(persisted.version).toBe(VERSION)
  expect(persisted.activeId).toBe(DEFAULT_WORKSPACE_ID)
  expect(persisted.workspaces[0].name).toBe('Main')
  expect(workspacePaneCount(loaded.workspaces[0]!)).toBe(3)
  expect(workspaceChatLeaves(loaded.workspaces[0]!)).toEqual(['a', 'b'])
})

test('createWorkspace creates an EMPTY workspace (no panes), activates it, and defaults to "Workspace N"', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  expect(leaves()).toEqual(['a', 'b'])

  expect(nextWorkspaceName(usePanes.getState().workspaces)).toBe('Workspace 2')
  const created = usePanes.getState().createWorkspace('', { color: 'lapis' })

  expect(created.name).toBe('Workspace 2')
  expect(created.color).toBe('lapis')
  expect(created.layout).toBeNull()
  expect(usePanes.getState().activeWorkspaceId).toBe(created.id)
  expect(leaves()).toEqual([])
  expect(usePanes.getState().focused).toBeNull()
  expect(usePanes.getState().selected).toBeNull()
  expect(localStorage.getItem(STORAGE_KEY)).toBeNull()

  // Main preserved its 2 panes in the store.
  const main = usePanes.getState().workspaces[0]!
  expect(main.name).toBe('Main')
  expect(workspacePaneCount(main)).toBe(2)

  // Next default name increments cleanly and avoids duplicates.
  const third = usePanes.getState().createWorkspace('Review')
  expect(third.name).toBe('Review')
  expect(nextWorkspaceName(usePanes.getState().workspaces)).toBe('Workspace 4')
})

test('switching workspaces swaps the full layout and switching back restores it exactly', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  const jobs = openTile({ kind: 'jobs', host: 'a', props: {} })!
  expect(leaves()).toEqual(['a', tileLeaf(jobs), 'b'])

  const review = usePanes.getState().createWorkspace('Review')
  expect(leaves()).toEqual([])

  // Populate Review via show_view (open_view) + a chat pane.
  const opened = applyLayoutOp({ op: 'open_view', path: '/tasks', title: 'Tasks' }, '')
  expect(opened.kind).toBe('done')
  usePanes.getState().place(tileLeaf(tileId('view', '', '/tasks')), 'c', 'left')
  expect(leaves()).toEqual(['c', tileLeaf(tileId('view', '', '/tasks'))])

  // Switch back to Main (⌘1 = index 0): Main's exact 3 panes return.
  const backMain = usePanes.getState().switchWorkspaceByIndex(0)
  expect(backMain?.id).toBe(DEFAULT_WORKSPACE_ID)
  expect(leaves()).toEqual(['a', tileLeaf(jobs), 'b'])
  expect(usePanes.getState().focused).toBe('a')

  // Switch to Review (⌘2 = index 1): Review's exact 2 panes return.
  const backReview = usePanes.getState().switchWorkspaceByIndex(1)
  expect(backReview?.id).toBe(review.id)
  expect(leaves()).toEqual(['c', tileLeaf(tileId('view', '', '/tasks'))])
  expect(usePanes.getState().focused).toBe('c')

  // Persisted across unmount + reload.
  untile()
  const reloaded = hydrateWorkspaces()
  expect(reloaded.activeId).toBe(review.id)
  expect(reloaded.workspaces.map((w) => w.name)).toEqual(['Main', 'Review'])
  expect(workspacePaneCount(reloaded.workspaces[0]!)).toBe(3)
  expect(workspacePaneCount(reloaded.workspaces[1]!)).toBe(2)
})

test('renameWorkspace updates name and rejects blank names; setWorkspaceColor sets and clears dot', () => {
  const { workspaces } = usePanes.getState()
  const mainId = workspaces[0]!.id

  expect(usePanes.getState().renameWorkspace(mainId, '   ')).toBe(false)
  expect(usePanes.getState().workspaces[0]!.name).toBe('Main')

  expect(usePanes.getState().renameWorkspace(mainId, '  Daily  ')).toBe(true)
  expect(usePanes.getState().workspaces[0]!.name).toBe('Daily')

  expect(usePanes.getState().setWorkspaceColor(mainId, 'malachite')).toBe(true)
  expect(usePanes.getState().workspaces[0]!.color).toBe('malachite')

  expect(usePanes.getState().setWorkspaceColor(mainId, '#2563eb')).toBe(true)
  expect(usePanes.getState().workspaces[0]!.color).toBe('lapis')

  expect(usePanes.getState().setWorkspaceColor(mainId, undefined)).toBe(true)
  expect(usePanes.getState().workspaces[0]!.color).toBeUndefined()

  const persisted = JSON.parse(localStorage.getItem(WORKSPACES_STORAGE_KEY)!)
  expect(persisted.workspaces[0].name).toBe('Daily')
  expect(persisted.workspaces[0].color).toBeUndefined()
})

test('deleteWorkspace refuses deleting the last workspace, deletes others, and renumbers ⌘N order', () => {
  tiling(['a'])
  const mainId = usePanes.getState().workspaces[0]!.id

  // Deleting the only workspace is not allowed.
  expect(usePanes.getState().deleteWorkspace(mainId)).toBe(false)
  expect(usePanes.getState().workspaces).toHaveLength(1)

  const w2 = usePanes.getState().createWorkspace('Review')
  usePanes.getState().place('', 'r1', 'right')
  const w3 = usePanes.getState().createWorkspace('Meetings')
  usePanes.getState().place('', 'm1', 'right')

  expect(usePanes.getState().workspaces.map((w) => w.name)).toEqual(['Main', 'Review', 'Meetings'])
  expect(usePanes.getState().activeWorkspaceId).toBe(w3.id)

  // Delete active workspace (Meetings): switches to adjacent Review (index 1).
  expect(usePanes.getState().deleteWorkspace(w3.id)).toBe(true)
  expect(usePanes.getState().workspaces.map((w) => w.name)).toEqual(['Main', 'Review'])
  expect(usePanes.getState().activeWorkspaceId).toBe(w2.id)
  expect(leaves()).toEqual(['r1'])

  // ⌘N order reflects current array order; out-of-range index returns null.
  expect(usePanes.getState().switchWorkspaceByIndex(2)).toBeNull()
  expect(usePanes.getState().switchWorkspaceByIndex(0)?.id).toBe(mainId)
  expect(leaves()).toEqual(['a'])

  // Reorder moves Review to ⌘1 (index 0) and Main to ⌘2 (index 1).
  expect(usePanes.getState().reorderWorkspace(1, 0)).toBe(true)
  expect(usePanes.getState().workspaces.map((w) => w.name)).toEqual(['Review', 'Main'])
  expect(usePanes.getState().switchWorkspaceByIndex(0)?.id).toBe(w2.id)
  expect(leaves()).toEqual(['r1'])

  // Delete inactive Main; cannot delete last remaining Review.
  expect(usePanes.getState().deleteWorkspace(mainId)).toBe(true)
  expect(usePanes.getState().workspaces.map((w) => w.id)).toEqual([w2.id])
  expect(usePanes.getState().deleteWorkspace(w2.id)).toBe(false)
})

test('dropping a sidebar payload onto an empty active workspace places it directly in that workspace', () => {
  tiling(['a'])
  usePanes.getState().createWorkspace('Empty')
  expect(leaves()).toEqual([])

  const inset = document.createElement('main')
  inset.getBoundingClientRect = () => ({ left: 0, top: 0, width: 600, height: 400, right: 600, bottom: 400, x: 0, y: 0, toJSON() {} })
  document.body.appendChild(inset)
  const prevFromPoint = document.elementFromPoint
  document.elementFromPoint = () => inset
  try {
    usePanes.getState().startPayloadDrag({ kind: 'view', path: '/costs', title: 'Costs' }, 'Costs', 0, 0)
    usePanes.getState().moveDrag(300, 200)
    expect(usePanes.getState().drag?.target?.edge).toBe('center')
    const dropped = usePanes.getState().endDrag(true)
    expect(dropped).toBe(tileLeaf(tileId('view', '', '/costs')))
    expect(leaves()).toEqual([tileLeaf(tileId('view', '', '/costs'))])
  } finally {
    document.elementFromPoint = prevFromPoint
    inset.remove()
  }

  // Main was untouched by the drop into Empty.
  usePanes.getState().switchWorkspaceByIndex(0)
  expect(leaves()).toEqual(['a'])
})

test('web views, talk panes, and closed list survive switching workspaces and back', () => {
  const ws = tiling(['a'])
  useWebViews.setState({
    views: {
      w1: { id: 'w1', session: 'a', url: 'https://example.com/', title: 'Example', current: 'https://example.com/', loading: false },
    },
  })
  usePanes.getState().place('a', webLeaf('w1'), 'right')
  placePayload('a', { kind: 'view', path: '/talk/a', title: 'Talk' }, 'bottom')
  const talkLeaf = tileLeaf(tileId('view', '', '/talk/a'))
  const jobsLeaf = tileLeaf(openTile({ kind: 'jobs', host: 'a', props: {} })!)

  const talkClosed = vi.fn()
  const offTalk = onPaneClosed(ws, talkLeaf, talkClosed)
  try {
    expect(leaves()).toEqual(expect.arrayContaining(['a', webLeaf('w1'), talkLeaf, jobsLeaf]))

    // Switch to a new workspace: outgoing web view is NOT closed, Talk pane does NOT fire onPaneClosed,
    // and incoming workspace's closed list stays empty.
    usePanes.getState().createWorkspace('Review')
    expect(useWebViews.getState().views.w1).toBeDefined()
    expect(talkClosed).not.toHaveBeenCalled()
    expect(usePanes.getState().closed).toEqual([])

    // Switch back to Main: all panes including web view, Talk, and jobs return intact.
    usePanes.getState().switchWorkspaceByIndex(0)
    expect(leaves()).toEqual(expect.arrayContaining(['a', webLeaf('w1'), talkLeaf, jobsLeaf]))
    expect(useWebViews.getState().views.w1).toBeDefined()
    expect(talkClosed).not.toHaveBeenCalled()
    expect(usePanes.getState().closed).toEqual([])
  } finally {
    offTalk()
    useWebViews.setState({ views: {} })
  }
})

test('closeAllTiles (byLayout = true) does not wipe persisted workspace tiles', () => {
  tiling(['a'])
  const jobsLeaf = tileLeaf(openTile({ kind: 'jobs', host: 'a', props: {} })!)
  expect(leaves()).toEqual(['a', jobsLeaf])

  // Mounted path (`relayout = true` in sync()): persisted workspace retains the tile.
  closeAllTiles()
  expect(leaves()).toEqual(['a'])
  const persistedMounted = JSON.parse(localStorage.getItem(WORKSPACES_STORAGE_KEY)!)
  expect(Object.keys(persistedMounted.workspaces[0].layout.views)).toEqual(expect.arrayContaining(['a', jobsLeaf]))
  expect(Object.keys(usePanes.getState().workspaces[0]!.layout!.views)).toEqual(expect.arrayContaining(['a', jobsLeaf]))

  // Unmounted path (`ws === null`, e.g. phone layout crossing): forget(ids, byLayout=true) keeps persisted tiles.
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  hydrateWorkspaces()
  tiling(['a'])
  const jobsLeaf2 = tileLeaf(openTile({ kind: 'jobs', host: 'a', props: {} })!)
  // Simulate React unmounting <Tiled> before useEffect([isMobile]) calls closeAllTiles()
  const docBefore = usePanes.getState().workspaces[0]!.layout!
  expect(Object.keys(docBefore.views)).toEqual(expect.arrayContaining(['a', jobsLeaf2]))
  usePanes.setState({ ws: null })
  closeAllTiles()
  expect(leaves()).toEqual(['a'])
  const persistedUnmounted = JSON.parse(localStorage.getItem(WORKSPACES_STORAGE_KEY)!)
  expect(Object.keys(persistedUnmounted.workspaces[0].layout.views)).toEqual(expect.arrayContaining(['a', jobsLeaf2]))
})

test('full-screen routes are remembered per workspace, persisted, cleared on pane routes, and ignore transient/popout routes', () => {
  tiling(['a'])
  const ws2 = usePanes.getState().createWorkspace('Review')
  expect(usePanes.getState().activeWorkspaceId).toBe(ws2.id)

  // Normal full-screen route is recorded on active workspace.
  usePanes.getState().setActiveWorkspaceRoute('/tasks')
  expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBe('/tasks')

  // Transient / auth / popout routes are never recorded and do not overwrite the saved route.
  for (const ignored of ['/link', '/link/abc', '/share', '/share/xyz', '/pty/s1/j1', '/tile/jobs/s1', '/web/w1', '/tasks?window=popout-page-tasks', '/']) {
    usePanes.getState().setActiveWorkspaceRoute(ignored)
    expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBe('/tasks')
  }

  // Switch to Main and back to Review -> navigateToWorkspace restores /tasks.
  usePanes.getState().switchWorkspaceByIndex(0)
  const nav = vi.fn()
  const backReview = usePanes.getState().switchWorkspace(ws2.id)!
  navigateToWorkspace(nav, backReview)
  expect(nav).toHaveBeenCalledExactlyOnceWith({ href: '/tasks' })

  // ignoreRoute bypasses the saved route and returns to workspace panes (/workspace when empty).
  nav.mockClear()
  navigateToWorkspace(nav, backReview, { ignoreRoute: true })
  expect(nav).toHaveBeenCalledExactlyOnceWith({ to: '/workspace' })

  // Route survives persistence / reload via hydrateWorkspaces().
  untile()
  const reloaded = hydrateWorkspaces()
  expect(reloaded.workspaces.find((w) => w.id === ws2.id)?.route).toBe('/tasks')

  // Navigating to a pane route (/c/* or /workspace) clears the remembered route.
  usePanes.getState().setActiveWorkspaceRoute('/c/a')
  expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBeUndefined()
  usePanes.getState().setActiveWorkspaceRoute('/attention?filter=unread')
  expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBe('/attention?filter=unread')
  usePanes.getState().setActiveWorkspaceRoute('/workspace')
  expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBeUndefined()
})

test('prepareStored with keep preserves a fresh session and its tiles even when not yet in sessions cache', () => {
  tiling(['new-s'])
  const jobsLeaf = tileLeaf(openTile({ kind: 'jobs', host: 'new-s', props: {} })!)
  usePanes.getState().place('new-s', 'deleted-s', 'right')
  untile()

  const engine = useEngines.getState().active
  prepareStored({ engine, sessions: new Set(['other']), types: new Set(TYPES), keep: 'new-s' })
  tiling([], { persisted: true })
  expect(leaves()).toEqual(['new-s', jobsLeaf])
})

test('migrates persisted legacy hex and unknown workspace colours to mineral keys and re-persists', () => {
  expect(WORKSPACE_COLORS).toBe(PROJECT_COLOR_KEYS)
  expect(normalizeWorkspaceColor('#f00')).toBe('carnelian')
  expect(normalizeWorkspaceColor('teal')).toBe('faience')
  expect(workspaceColorClass('lapis')).toBe('bg-project-lapis')
  expect(workspaceColorClass('#2563eb')).toBe('bg-project-lapis')
  expect(workspaceColorClass(undefined)).toBeUndefined()

  localStorage.setItem(
    WORKSPACES_STORAGE_KEY,
    JSON.stringify({
      version: VERSION,
      activeId: 'w-carnelian',
      workspaces: [
        { id: 'w-carnelian', name: 'Carnelian', color: '#8f2f1f', layout: null },
        { id: 'w-lapis', name: 'Lapis', color: '#2563eb', layout: null },
        { id: 'w-malachite', name: 'Malachite', color: '#16a34a', layout: null },
        { id: 'w-sand', name: 'Sand', color: '#b7791f', layout: null },
        { id: 'w-slate', name: 'Slate', color: '#6b7280', layout: null },
        { id: 'w-red', name: 'Bright Red', color: '#ff0000', layout: null },
        { id: 'w-bogus', name: 'Bogus', color: 'bogus', layout: null },
        { id: 'w-none', name: 'Plain', layout: null },
      ],
    }),
  )

  const loaded = hydrateWorkspaces()
  const byId = Object.fromEntries(loaded.workspaces.map((w) => [w.id, w.color]))
  expect(byId).toEqual({
    'w-carnelian': 'carnelian',
    'w-lapis': 'lapis',
    'w-malachite': 'malachite',
    'w-sand': 'sand',
    'w-slate': 'slate',
    'w-red': 'carnelian',
    'w-bogus': 'slate',
    'w-none': undefined,
  })

  const persisted = JSON.parse(localStorage.getItem(WORKSPACES_STORAGE_KEY)!) as {
    workspaces: { id: string; color?: string }[]
  }
  const persistedById = Object.fromEntries(persisted.workspaces.map((w) => [w.id, w.color]))
  expect(persistedById).toEqual(byId)
  expect('color' in persisted.workspaces.find((w) => w.id === 'w-none')!).toBe(false)
})
