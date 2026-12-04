import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useEngines } from '@/link/engines'
import { navigateToWorkspace } from '@/components/chat/Panes'
import {
  applyLayoutOp,
  applyServerWorkspaces,
  DEFAULT_WORKSPACE_ID,
  DEFAULT_WORKSPACE_NAME,
  handleWorkspacesStorageEvent,
  hydrateWorkspaces,
  nextWorkspaceName,
  normalizeWorkspaceColor,
  onPaneClosed,
  placePayload,
  prepareStored,
  pruneSessionFromAllWorkspaces,
  readLayoutsV2,
  STORAGE_KEY,
  tileLeaf,
  upsertServerWorkspace,
  usePanes,
  VERSION,
  WORKSPACE_COLORS,
  WORKSPACE_LAYOUTS_V2_KEY,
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
  useEngines.setState({ active: 'local' })
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
})

afterEach(() => {
  untile()
  useEngines.setState({ active: 'local' })
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
})

test('migrates existing saved layout from theuth.panes into a first space named "Main" in v2 storage', () => {
  // Seed a legacy layout via Trellis, then remove v2 & legacy workspaces so we simulate upgrading from single-layout.
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  const noteId = openTile({ kind: 'note', host: 'b', key: 'n1', props: { doc: 'n1' } })!
  untile()
  const legacyRaw = localStorage.getItem(STORAGE_KEY)
  expect(legacyRaw).toBeTruthy()

  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  const loaded = hydrateWorkspaces()

  expect(loaded.activeId).toBe(DEFAULT_WORKSPACE_ID)
  expect(loaded.workspaces).toHaveLength(1)
  expect(loaded.workspaces[0]!.name).toBe(DEFAULT_WORKSPACE_NAME)
  expect(loaded.workspaces[0]!.layout).not.toBeNull()
  expect(Object.keys(loaded.workspaces[0]!.layout!.views)).toEqual(
    expect.arrayContaining(['a', 'b', tileLeaf(noteId)]),
  )

  // Persisted under WORKSPACE_LAYOUTS_V2_KEY scoped by engineId.
  const persisted = readLayoutsV2()
  expect(persisted.version).toBe(2)
  expect(persisted.byEngine.local?.activeId).toBe(DEFAULT_WORKSPACE_ID)
  expect(Object.keys(persisted.byEngine.local!.spaces[DEFAULT_WORKSPACE_ID]!.layout!.views)).toEqual(
    expect.arrayContaining(['a', 'b', tileLeaf(noteId)]),
  )
  expect(workspacePaneCount(loaded.workspaces[0]!)).toBe(3)
  expect(workspaceChatLeaves(loaded.workspaces[0]!)).toEqual(['a', 'b'])
})

test('createWorkspace creates an EMPTY space (no panes), activates it, and defaults to "Space N"', () => {
  tiling(['a'])
  usePanes.getState().place('a', 'b', 'right')
  expect(leaves()).toEqual(['a', 'b'])

  expect(nextWorkspaceName(usePanes.getState().workspaces)).toBe('Space 2')
  const created = usePanes.getState().createWorkspace('', { color: 'lapis' })

  expect(created.name).toBe('Space 2')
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
  expect(nextWorkspaceName(usePanes.getState().workspaces)).toBe('Space 4')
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

test('renameWorkspace protects Main and rejects blank names; setWorkspaceColor sets and clears dot', () => {
  const mainId = usePanes.getState().workspaces[0]!.id
  expect(usePanes.getState().renameWorkspace(mainId, 'Daily')).toBe(false)
  expect(usePanes.getState().workspaces[0]!.name).toBe('Main')

  const custom = usePanes.getState().createWorkspace('Drafts', { activate: false })
  expect(usePanes.getState().renameWorkspace(custom.id, '   ')).toBe(false)
  expect(usePanes.getState().workspaces.find((w) => w.id === custom.id)?.name).toBe('Drafts')

  expect(usePanes.getState().renameWorkspace(custom.id, '  Daily  ')).toBe(true)
  expect(usePanes.getState().workspaces.find((w) => w.id === custom.id)?.name).toBe('Daily')

  expect(usePanes.getState().setWorkspaceColor(custom.id, 'malachite')).toBe(true)
  expect(usePanes.getState().workspaces.find((w) => w.id === custom.id)?.color).toBe('malachite')

  expect(usePanes.getState().setWorkspaceColor(custom.id, '#2563eb')).toBe(true)
  expect(usePanes.getState().workspaces.find((w) => w.id === custom.id)?.color).toBe('lapis')

  expect(usePanes.getState().setWorkspaceColor(custom.id, undefined)).toBe(true)
  expect(usePanes.getState().workspaces.find((w) => w.id === custom.id)?.color).toBeUndefined()

  const persisted = readLayoutsV2()
  expect(persisted.byEngine.local?.localMeta?.[custom.id]?.name).toBe('Daily')
  expect(persisted.byEngine.local?.localMeta?.[custom.id]?.color).toBeUndefined()
})

test('Main is never deletable and never reordered off slot 0; ⌘N skips archived spaces', () => {
  tiling(['a'])
  const mainId = usePanes.getState().workspaces[0]!.id

  // Main cannot be deleted alone or with other spaces present.
  expect(usePanes.getState().deleteWorkspace(mainId)).toBe(false)

  const w2 = usePanes.getState().createWorkspace('Review')
  usePanes.getState().place('', 'r1', 'right')
  const archived = usePanes.getState().createWorkspace('Old', { status: 'archived', activate: false })
  const w3 = usePanes.getState().createWorkspace('Meetings')
  usePanes.getState().place('', 'm1', 'right')

  expect(usePanes.getState().deleteWorkspace(mainId)).toBe(false)
  expect(usePanes.getState().reorderWorkspace(1, 0)).toBe(false)
  expect(usePanes.getState().reorderWorkspace(0, 1)).toBe(false)

  // ⌘1 = Main, ⌘2 = Review, ⌘3 = Meetings (archived Old is skipped!), ⌘4 = null.
  expect(usePanes.getState().switchWorkspaceByIndex(0)?.id).toBe(mainId)
  expect(usePanes.getState().switchWorkspaceByIndex(1)?.id).toBe(w2.id)
  expect(usePanes.getState().switchWorkspaceByIndex(2)?.id).toBe(w3.id)
  expect(usePanes.getState().switchWorkspaceByIndex(3)).toBeNull()
  expect(usePanes.getState().activeWorkspaceId).not.toBe(archived.id)

  // Delete active Meetings: falls back cleanly to Review.
  expect(usePanes.getState().deleteWorkspace(w3.id)).toBe(true)
  expect(usePanes.getState().activeWorkspaceId).toBe(w2.id)
  expect(leaves()).toEqual(['r1'])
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
  const persistedMounted = readLayoutsV2()
  expect(Object.keys(persistedMounted.byEngine.local!.spaces[DEFAULT_WORKSPACE_ID]!.layout!.views)).toEqual(
    expect.arrayContaining(['a', jobsLeaf]),
  )
  expect(Object.keys(usePanes.getState().workspaces[0]!.layout!.views)).toEqual(expect.arrayContaining(['a', jobsLeaf]))

  // Unmounted path (`ws === null`, e.g. phone layout crossing): forget(ids, byLayout=true) keeps persisted tiles.
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  hydrateWorkspaces()
  tiling(['a'])
  const jobsLeaf2 = tileLeaf(openTile({ kind: 'jobs', host: 'a', props: {} })!)
  // Simulate React unmounting <Tiled> before useEffect([isMobile]) calls closeAllTiles()
  const docBefore = usePanes.getState().workspaces[0]!.layout!
  expect(Object.keys(docBefore.views)).toEqual(expect.arrayContaining(['a', jobsLeaf2]))
  usePanes.setState({ ws: null })
  closeAllTiles()
  expect(leaves()).toEqual(['a'])
  const persistedUnmounted = readLayoutsV2()
  expect(Object.keys(persistedUnmounted.byEngine.local!.spaces[DEFAULT_WORKSPACE_ID]!.layout!.views)).toEqual(
    expect.arrayContaining(['a', jobsLeaf2]),
  )
})

test('full-screen routes are remembered per space, harness-wide routes are never saved, and pane routes clear it', () => {
  tiling(['a'])
  const ws2 = usePanes.getState().createWorkspace('Review')
  expect(usePanes.getState().activeWorkspaceId).toBe(ws2.id)

  // Space-local full-screen route is recorded on active space.
  usePanes.getState().setActiveWorkspaceRoute('/tasks')
  expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBe('/tasks')

  // Transient, popout, and harness-wide routes are NEVER saved and do not overwrite the saved route.
  for (const ignored of [
    '/link',
    '/link/abc',
    '/share',
    '/share/xyz',
    '/pty/s1/j1',
    '/tile/jobs/s1',
    '/web/w1',
    '/tasks?window=popout-page-tasks',
    '/',
    '/attention',
    '/attention?filter=unread',
    '/costs',
    '/settings',
    '/settings/general',
    '/projects',
    '/projects/alpha',
    '/knowledge',
    '/agents',
    '/routines',
  ]) {
    usePanes.getState().setActiveWorkspaceRoute(ignored)
    expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBe('/tasks')
  }

  // Switch to Main and back to Review -> navigateToWorkspace restores /tasks.
  usePanes.getState().switchWorkspaceByIndex(0)
  const nav = vi.fn()
  const backReview = usePanes.getState().switchWorkspace(ws2.id)!
  navigateToWorkspace(nav, backReview)
  expect(nav).toHaveBeenCalledExactlyOnceWith({ href: '/tasks' })

  // ignoreRoute bypasses the saved route and returns to space panes (/workspace when empty).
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
  usePanes.getState().setActiveWorkspaceRoute('/notes/doc-1')
  expect(usePanes.getState().workspaces.find((w) => w.id === ws2.id)?.route).toBe('/notes/doc-1')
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

  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  const loaded = hydrateWorkspaces()
  const byId = Object.fromEntries(loaded.workspaces.map((w) => [w.id, w.color]))
  expect(byId).toEqual({
    main: undefined,
    'w-carnelian': 'carnelian',
    'w-lapis': 'lapis',
    'w-malachite': 'malachite',
    'w-sand': 'sand',
    'w-slate': 'slate',
    'w-red': 'carnelian',
    'w-bogus': 'slate',
    'w-none': undefined,
  })

  const persisted = readLayoutsV2()
  const persistedById = Object.fromEntries(
    Object.entries(persisted.byEngine.local?.localMeta ?? {}).map(([id, meta]) => [id, meta.color]),
  )
  expect(persistedById).toEqual(byId)
  expect('color' in (persisted.byEngine.local?.localMeta?.['w-none'] ?? {})).toBe(false)
})

test('prepareStored on engine switch never wipes another engine saved layout', () => {
  useEngines.setState({ active: 'engine-a' })
  hydrateWorkspaces('engine-a')
  tiling(['a1'])
  usePanes.getState().place('a1', 'a2', 'right')
  untile()

  // Switch to engine-b and run prepareStored: engine-b starts empty, engine-a keeps [a1, a2].
  useEngines.setState({ active: 'engine-b' })
  prepareStored({ engine: 'engine-b', sessions: new Set(['b1']), types: new Set(TYPES) })
  expect(usePanes.getState().workspaces[0]!.layout).toBeNull()

  const v2 = readLayoutsV2()
  expect(Object.keys(v2.byEngine['engine-a']!.spaces[DEFAULT_WORKSPACE_ID]!.layout!.views)).toEqual(
    expect.arrayContaining(['a1', 'a2']),
  )

  // Switch back to engine-a: exact layout returns.
  useEngines.setState({ active: 'engine-a' })
  hydrateWorkspaces('engine-a')
  expect(Object.keys(usePanes.getState().workspaces[0]!.layout!.views)).toEqual(
    expect.arrayContaining(['a1', 'a2']),
  )
})

test('pruneSessionFromAllWorkspaces prunes deleted session and its tiles from ALL stored layouts, not only active', () => {
  tiling(['s-dead'])
  const deadTile = tileLeaf(openTile({ kind: 'jobs', host: 's-dead', props: {} })!)
  usePanes.getState().place('s-dead', 's-keep', 'right')
  expect(leaves()).toEqual(expect.arrayContaining(['s-dead', deadTile, 's-keep']))

  // Create second space and switch to it so Main is inactive in storage.
  const work = usePanes.getState().createWorkspace('Work')
  usePanes.getState().place('', 's-other', 'right')
  expect(usePanes.getState().activeWorkspaceId).toBe(work.id)

  // Prune s-dead while Work is active: Main's stored layout drops s-dead + deadTile and keeps s-keep.
  pruneSessionFromAllWorkspaces('s-dead')
  const mainRec = usePanes.getState().workspaces.find((w) => w.id === DEFAULT_WORKSPACE_ID)!
  expect(Object.keys(mainRec.layout!.views)).toEqual(['s-keep'])
  const persistedMain = readLayoutsV2().byEngine.local!.spaces[DEFAULT_WORKSPACE_ID]!.layout!
  expect(Object.keys(persistedMain.views)).toEqual(['s-keep'])
  // Active Work space is untouched.
  expect(leaves()).toEqual(['s-other'])
})

test('storage event listener syncs another tab updates to theuth.workspaceLayouts.v2 without clobbering mounted active layout', () => {
  tiling(['a'])
  const review = usePanes.getState().createWorkspace('Review')
  usePanes.getState().switchWorkspace(DEFAULT_WORKSPACE_ID)

  // Simulate another tab updating Review's route and lastProject in localStorage.
  const v2 = readLayoutsV2()
  v2.byEngine.local!.spaces[review.id] = {
    layout: null,
    route: '/notes/n42',
    lastProject: 'alpha',
  }
  const serialized = JSON.stringify(v2)
  localStorage.setItem(WORKSPACE_LAYOUTS_V2_KEY, serialized)
  handleWorkspacesStorageEvent({ key: WORKSPACE_LAYOUTS_V2_KEY, newValue: serialized })

  const updatedReview = usePanes.getState().workspaces.find((w) => w.id === review.id)!
  expect(updatedReview.route).toBe('/notes/n42')
  expect(updatedReview.lastProject).toBe('alpha')
  // Mounted Main layout is untouched.
  expect(leaves()).toEqual(['a'])
})

test('active custom Space and its cached metadata survive reload after server sync (joint review #2)', () => {
  // Fresh boot seeds localOrder = ['main'] in v2 storage.
  tiling(['main-chat'])
  expect(readLayoutsV2().byEngine.local?.localOrder).toEqual([DEFAULT_WORKSPACE_ID])

  // Engine connects and syncs server workspaces.
  applyServerWorkspaces('local', [
    {
      id: 'ws_01work',
      name: 'Work',
      status: 'active',
      sort_key: 'a0',
      color: 'lapis',
      icon: 'briefcase',
      projects: ['Alpha', 'Beta'],
      environments: [],
      created_ms: 1000,
      updated_ms: 1000,
      archived_ms: null,
    },
  ])

  // Create/upsert another server Space and switch into it, opening a pane there.
  upsertServerWorkspace('local', {
    id: 'ws_01ops',
    name: 'Ops',
    status: 'active',
    sort_key: 'a1',
    color: 'malachite',
    icon: 'terminal',
    projects: ['Infra'],
    environments: [],
    created_ms: 2000,
    updated_ms: 2000,
    archived_ms: null,
  })
  usePanes.getState().switchWorkspace('ws_01ops')
  usePanes.getState().place('', 'ops-chat', 'right')
  expect(usePanes.getState().activeWorkspaceId).toBe('ws_01ops')

  // Simulate app restart / reload before server sync completes.
  untile()
  const reloaded = hydrateWorkspaces('local')
  expect(reloaded.activeId).toBe('ws_01ops')
  const ops = reloaded.workspaces.find((w) => w.id === 'ws_01ops')
  expect(ops).toMatchObject({
    id: 'ws_01ops',
    name: 'Ops',
    color: 'malachite',
    icon: 'terminal',
    status: 'active',
    sort_key: 'a1',
    projects: ['Infra'],
  })
  expect(workspaceChatLeaves(ops!)).toEqual(['ops-chat'])

  // Even if an older v2 bucket had stale localOrder = ['main'], unioning bucket.spaces preserves activeId.
  const v2 = readLayoutsV2()
  v2.byEngine.local!.localOrder = [DEFAULT_WORKSPACE_ID]
  localStorage.setItem(WORKSPACE_LAYOUTS_V2_KEY, JSON.stringify(v2))
  const reloadedFromStaleOrder = hydrateWorkspaces('local')
  expect(reloadedFromStaleOrder.activeId).toBe('ws_01ops')
  expect(reloadedFromStaleOrder.workspaces.some((w) => w.id === 'ws_01ops')).toBe(true)
})
