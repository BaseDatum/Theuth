import '../components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { useEngines } from '@/link/engines'
import {
  archiveSpace,
  createSpace,
  deleteSpace,
  inLens,
  lastProject,
  MAIN_ID,
  MAIN_LENS,
  otherSpacesForProject,
  rememberProject,
  restoreSpace,
  setSpaceEnvironment,
  setSpaceProjects,
  soleProjectsOfSpace,
  spacesOfProject,
  switchSpace,
  syncSpacesForEngine,
  toOrderedLenses,
  useSpacesUi,
  type Lens,
} from './lens'
import {
  hydrateWorkspaces,
  newDraft,
  readLayoutsV2,
  STORAGE_KEY,
  usePanes,
  VERSION,
  DEFAULT_WORKSPACE_ID,
  DEFAULT_WORKSPACE_NAME,
  WORKSPACE_LAYOUTS_V2_KEY,
  WORKSPACES_STORAGE_KEY,
} from './panes'
import { createWorkspacesApi, type RpcCaller, type Workspace } from './workspaces-api'
import { tiling, untile } from './panes.testing'
import { useNotices } from '@/store/notices'
import { active } from '@/store/engine-scope'
import type { RpcClient } from '@/rpc/client'
import { disconnected } from '@/rpc/discovery'

function makeWs(overrides: Partial<Workspace> & Pick<Workspace, 'id' | 'name'>): Workspace {
  return {
    status: 'active',
    sort_key: 'm',
    color: null,
    icon: null,
    created_ms: 1000,
    projects: [],
    environments: [],
    ...overrides,
  }
}

beforeEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  useEngines.setState({ active: 'local' })
  useSpacesUi.setState({ remoteArchivedSpace: null })
  useNotices.getState().clear()
  hydrateWorkspaces()
})

afterEach(() => {
  untile()
  localStorage.removeItem(STORAGE_KEY)
  localStorage.removeItem(WORKSPACES_STORAGE_KEY)
  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  useEngines.setState({ active: 'local' })
  useSpacesUi.setState({ remoteArchivedSpace: null })
})

test('inLens returns true for everything in Main and filters scoped lenses strictly', () => {
  expect(MAIN_ID).toBe('main')
  expect(inLens(MAIN_LENS, 'alpha')).toBe(true)
  expect(inLens(MAIN_LENS, null)).toBe(true)
  expect(inLens(MAIN_LENS, undefined)).toBe(true)

  const scoped: Lens = { id: 'ws-1', name: 'Client A', status: 'active', projects: ['alpha', 'beta'] }
  expect(inLens(scoped, 'alpha')).toBe(true)
  expect(inLens(scoped, 'beta')).toBe(true)
  expect(inLens(scoped, 'gamma')).toBe(false)
  expect(inLens(scoped, null)).toBe(false)
  expect(inLens(scoped, undefined)).toBe(false)

  const empty: Lens = { id: 'ws-2', name: 'Empty', status: 'active', projects: [] }
  expect(inLens(empty, 'alpha')).toBe(false)
  expect(inLens(empty, null)).toBe(false)
})

test('rememberProject and lastProject are scoped per device and per engine', () => {
  expect(lastProject('ws-1')).toBeNull()

  rememberProject('ws-1', 'alpha')
  expect(lastProject('ws-1')).toBe('alpha')
  expect(lastProject('ws-2')).toBeNull()

  useEngines.setState({ active: 'remote-1' })
  expect(lastProject('ws-1')).toBeNull()
  rememberProject('ws-1', 'gamma')
  expect(lastProject('ws-1')).toBe('gamma')

  useEngines.setState({ active: 'local' })
  expect(lastProject('ws-1')).toBe('alpha')

  rememberProject('ws-1', null)
  expect(lastProject('ws-1')).toBeNull()
})

test('switchSpace switches the active space id', () => {
  const created = usePanes.getState().createWorkspace('Work', { activate: false })
  expect(usePanes.getState().activeWorkspaceId).toBe(MAIN_ID)
  switchSpace(created.id)
  expect(usePanes.getState().activeWorkspaceId).toBe(created.id)
  switchSpace(MAIN_ID)
  expect(usePanes.getState().activeWorkspaceId).toBe(MAIN_ID)
})

test('workspaces-api sends exact positional RPC params matching Rust WorkspacesApi signatures', async () => {
  const call = vi.fn().mockResolvedValue({})
  const api = createWorkspacesApi({ call })

  await api.workspaces_list(true)
  expect(call).toHaveBeenLastCalledWith('workspaces_list', [true])

  await api.workspace_create('Alpha', ['p1'], 'lapis', 'Code', 'a', null)
  expect(call).toHaveBeenLastCalledWith('workspace_create', ['Alpha', ['p1'], 'lapis', 'Code', 'a', null])

  await api.workspace_update('ws-1', 'Beta', 'ochre', 'Star', 'b', 'active')
  expect(call).toHaveBeenLastCalledWith('workspace_update', ['ws-1', 'Beta', 'ochre', 'Star', 'b', 'active'])

  await api.workspace_set_projects('ws-1', ['p2'], ['p1'])
  expect(call).toHaveBeenLastCalledWith('workspace_set_projects', ['ws-1', ['p2'], ['p1']])

  await api.workspace_archive('ws-1')
  expect(call).toHaveBeenLastCalledWith('workspace_archive', ['ws-1'])

  await api.workspace_restore('ws-1')
  expect(call).toHaveBeenLastCalledWith('workspace_restore', ['ws-1'])

  await api.workspace_delete('ws-1')
  expect(call).toHaveBeenLastCalledWith('workspace_delete', ['ws-1'])

  await api.get_workspace_environments('ws-1')
  expect(call).toHaveBeenLastCalledWith('get_workspace_environments', ['ws-1'])

  await api.set_workspace_environments('ws-1', 'staging', true, 'available')
  expect(call).toHaveBeenLastCalledWith('set_workspace_environments', ['ws-1', 'staging', true, 'available'])

  await api.new_item_defaults('ws-1', null, 'p1')
  expect(call).toHaveBeenLastCalledWith('new_item_defaults', ['ws-1', null, 'p1'])

  await api.workspace_focus('ws-1', 'p1')
  expect(call).toHaveBeenLastCalledWith('workspace_focus', ['ws-1', 'p1'])
})

test('one-time migration per engine: uploads new legacy spaces, merges existing spaces by normalized name, and moves layouts to v2', async () => {
  // Build two real Trellis layout documents for legacy Main, Client A (will merge by name), and Review (will create).
  tiling(['main-chat'])
  const mainDoc = usePanes.getState().ws!.getDocument()
  untile()
  tiling(['client-chat'])
  const clientDoc = usePanes.getState().ws!.getDocument()
  untile()
  tiling(['review-chat'])
  const reviewDoc = usePanes.getState().ws!.getDocument()
  untile()

  localStorage.removeItem(WORKSPACE_LAYOUTS_V2_KEY)
  localStorage.removeItem(STORAGE_KEY)
  localStorage.setItem(
    WORKSPACES_STORAGE_KEY,
    JSON.stringify({
      version: VERSION,
      activeId: 'legacy-client',
      workspaces: [
        { id: 'main', name: 'Main', layout: mainDoc },
        { id: 'legacy-client', name: '  Client A ', color: '#2563eb', layout: clientDoc, route: '/tasks' },
        { id: 'legacy-review', name: 'Review', color: 'malachite', layout: reviewDoc },
      ],
    }),
  )
  hydrateWorkspaces('local')

  // Server already has "client a" (from another device) under id 'srv-client-a'.
  const existingServerClient = makeWs({
    id: 'srv-client-a',
    name: 'client a',
    sort_key: 'a',
    projects: ['acme'],
  })
  const createdReview = makeWs({
    id: 'srv-review',
    name: 'Review',
    sort_key: 'b',
    color: 'malachite',
    projects: [],
  })

  const call = vi.fn(async (method: string, params: unknown[]) => {
    if (method === 'workspaces_list') return [existingServerClient]
    if (method === 'workspace_create') {
      expect(params[0]).toBe('Review')
      expect(params[1]).toEqual([])
      expect(params[2]).toBe('malachite')
      return createdReview
    }
    throw new Error(`Unexpected RPC ${method}`)
  })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }

  await syncSpacesForEngine('local', caller)

  // workspace_create called ONLY for Review (Client A merged by normalized name!).
  const createCalls = call.mock.calls.filter(([m]) => m === 'workspace_create')
  expect(createCalls).toHaveLength(1)
  expect(createCalls[0]![1]).toEqual(['Review', [], 'malachite', null, null, null])

  // Active space remapped seamlessly to merged server id without a false remote-delete notice.
  expect(usePanes.getState().activeWorkspaceId).toBe('srv-client-a')
  expect(useNotices.getState().history).toHaveLength(0)

  // Layouts moved under server ids in theuth.workspaceLayouts.v2['local'] and stale legacy ids removed.
  const v2 = readLayoutsV2()
  expect(v2.byEngine.local?.migrated).toBe(true)
  expect(v2.byEngine.local?.activeId).toBe('srv-client-a')
  expect(v2.byEngine.local?.spaces['legacy-client']).toBeUndefined()
  expect(v2.byEngine.local?.spaces['legacy-review']).toBeUndefined()
  expect(Object.keys(v2.byEngine.local!.spaces.main!.layout!.views)).toEqual(['main-chat'])
  expect(Object.keys(v2.byEngine.local!.spaces['srv-client-a']!.layout!.views)).toEqual(['client-chat'])
  expect(v2.byEngine.local!.spaces['srv-client-a']!.route).toBe('/tasks')
  expect(Object.keys(v2.byEngine.local!.spaces['srv-review']!.layout!.views)).toEqual(['review-chat'])

  // Second sync on same engine does NOT re-run migration.
  call.mockClear()
  call.mockImplementation(async (method: string) => {
    if (method === 'workspaces_list') return [existingServerClient, createdReview]
    throw new Error(`Should not call ${method} again`)
  })
  await syncSpacesForEngine('local', caller)
  expect(call.mock.calls.filter(([m]) => m === 'workspace_create')).toHaveLength(0)
})

test('server sync orders Main first, active by sort_key, archived last; ⌘N skips archived; remote delete & archive handled', async () => {
  const wsB = makeWs({ id: 'ws-b', name: 'Beta', sort_key: 'b', projects: ['p-beta'] })
  const wsA = makeWs({ id: 'ws-a', name: 'Alpha', sort_key: 'a', projects: ['p-alpha'] })
  const wsArch = makeWs({ id: 'ws-arch', name: 'Old', status: 'archived', sort_key: 'a0', projects: ['p-old'] })

  let serverState: Workspace[] = [wsB, wsArch, wsA]
  const caller: RpcCaller = {
    call: vi.fn(async (method: string) => {
      if (method === 'workspaces_list') return serverState
      return {}
    }) as RpcCaller['call'],
  }

  await syncSpacesForEngine('local', caller)
  const ordered = toOrderedLenses(usePanes.getState().workspaces)
  expect(ordered.map((l) => l.id)).toEqual(['main', 'ws-a', 'ws-b', 'ws-arch'])

  // ⌘1 = Main, ⌘2 = Alpha (sort_key 'a'), ⌘3 = Beta (sort_key 'b'), ⌘4 = null (Old archived skipped!).
  expect(usePanes.getState().switchWorkspaceByIndex(0)?.id).toBe('main')
  expect(usePanes.getState().switchWorkspaceByIndex(1)?.id).toBe('ws-a')
  expect(usePanes.getState().switchWorkspaceByIndex(2)?.id).toBe('ws-b')
  expect(usePanes.getState().switchWorkspaceByIndex(3)).toBeNull()

  // Active is ws-b. Remote archive of ws-b keeps user on ws-b and sets remoteArchivedSpace banner!
  serverState = [wsA, { ...wsB, status: 'archived' }, wsArch]
  await syncSpacesForEngine('local', caller)
  expect(usePanes.getState().activeWorkspaceId).toBe('ws-b')
  expect(useSpacesUi.getState().remoteArchivedSpace).toEqual({ id: 'ws-b', name: 'Beta' })

  // Switching away clears the remote-archived banner.
  switchSpace('ws-a')
  expect(useSpacesUi.getState().remoteArchivedSpace).toBeNull()

  // Remote delete of active space ws-a switches to Main and emits a toast.
  serverState = [{ ...wsB, status: 'archived' }, wsArch]
  await syncSpacesForEngine('local', caller)
  expect(usePanes.getState().activeWorkspaceId).toBe('main')
  expect(useNotices.getState().history.some((n) => n.text.includes('Alpha') && n.text.includes('Main'))).toBe(true)
})

test('spacesOfProject names the active custom spaces holding a project, in space order, never Main or an archived one', () => {
  const spaces: Lens[] = [
    MAIN_LENS,
    { id: 'ws-1', name: '4aDay', status: 'active', projects: ['alpha'] },
    { id: 'ws-2', name: 'Work', status: 'active', projects: ['alpha', 'beta'] },
    { id: 'ws-3', name: 'Old', status: 'archived', projects: ['alpha', 'beta'] },
    { id: 'ws-4', name: 'Side', status: 'active', projects: [] },
  ]
  expect(spacesOfProject(spaces, 'alpha')).toEqual(['4aDay', 'Work'])
  expect(spacesOfProject(spaces, 'beta')).toEqual(['Work'])
  expect(spacesOfProject(spaces, 'unfiled')).toEqual([])
  expect(spacesOfProject([MAIN_LENS], 'alpha')).toEqual([])
})

test('otherSpacesForProject, soleProjectsOfSpace, and RPC mutation helpers work cleanly', async () => {
  const spaces: Lens[] = [
    MAIN_LENS,
    { id: 'ws-1', name: 'Work', status: 'active', projects: ['shared', 'only-work'] },
    { id: 'ws-2', name: 'Client', status: 'active', projects: ['shared', 'only-client'] },
    { id: 'ws-3', name: 'Old', status: 'archived', projects: ['only-work'] },
  ]
  expect(otherSpacesForProject(spaces, 'shared', 'ws-1')).toEqual(['Client'])
  expect(otherSpacesForProject(spaces, 'only-work', 'ws-1')).toEqual([])
  expect(soleProjectsOfSpace(spaces, 'ws-1')).toEqual(['only-work'])

  const call = vi.fn(async (method: string, params: unknown[]) => {
    if (method === 'workspace_create') {
      return makeWs({ id: 'ws-new', name: String(params[0]), projects: (params[1] as string[]) ?? [] })
    }
    if (method === 'workspace_set_projects') {
      return makeWs({ id: String(params[0]), name: 'Created', projects: ['alpha'] })
    }
    if (method === 'set_workspace_environments') {
      return { environments: [{ env: String(params[1]), mode: String(params[3] ?? 'on') }] }
    }
    if (method === 'workspace_archive') {
      return { projects_only_here: ['alpha'] }
    }
    if (method === 'workspace_restore') {
      return makeWs({ id: String(params[0]), name: 'Created', status: 'active', projects: ['alpha'] })
    }
    if (method === 'workspace_delete') {
      return { deleted: true }
    }
    return {}
  })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }

  const created = await createSpace({ name: 'Created', projects: [], activate: true }, caller)
  expect(created.id).toBe('ws-new')
  expect(usePanes.getState().activeWorkspaceId).toBe('ws-new')

  await setSpaceProjects('ws-new', { add: ['alpha'] }, caller)
  expect(usePanes.getState().workspaces.find((w) => w.id === 'ws-new')?.projects).toEqual(['alpha'])

  const envs = await setSpaceEnvironment('ws-new', 'prod', true, 'available', caller)
  expect(envs.environments).toEqual([{ env: 'prod', mode: 'available' }])

  const archived = await archiveSpace('ws-new', caller)
  expect(archived.projects_only_here).toEqual(['alpha'])
  expect(usePanes.getState().activeWorkspaceId).toBe('main')

  await restoreSpace('ws-new', caller)
  expect(usePanes.getState().workspaces.find((w) => w.id === 'ws-new')?.status).toBe('active')

  // Main cannot be deleted or archived.
  expect(await deleteSpace(MAIN_ID, caller)).toBe(false)
  await expect(archiveSpace(MAIN_ID, caller)).rejects.toThrow(/Main/)

  expect(await deleteSpace('ws-new', caller)).toBe(true)
  expect(usePanes.getState().workspaces.some((w) => w.id === 'ws-new')).toBe(false)
})

test('workspace_focus RPC fires on sync, switchSpace, and rememberProject and ignores errors', async () => {
  const call = vi.fn(async (method: string) => {
    if (method === 'workspaces_list') {
      return [makeWs({ id: 'ws-a', name: 'Alpha', sort_key: 'a', projects: ['p-alpha', 'p-beta'] })]
    }
    if (method === 'workspace_focus') return undefined
    return {}
  })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }

  // 1. Connect/sync reports Main as null workspace.
  await syncSpacesForEngine('local', caller)
  expect(call).toHaveBeenCalledWith('workspace_focus', [null, null])

  // Wire active engine connection so switchSpace and rememberProject can reach it.
  const conn = active().connection
  conn.setState({
    state: 'open',
    client: caller as unknown as RpcClient,
    discovery: {
      phase: 'legacy',
      capabilities: null,
      document: null,
      unavailable: new Set(),
    },
  })

  try {
    call.mockClear()
    rememberProject('ws-a', 'p-alpha')
    // Not active yet -> should not report focus for inactive space.
    expect(call).not.toHaveBeenCalledWith('workspace_focus', expect.anything())

    // 2. switchSpace reports ('ws-a', 'p-alpha').
    switchSpace('ws-a')
    expect(call).toHaveBeenCalledWith('workspace_focus', ['ws-a', 'p-alpha'])

    // 3. rememberProject on the active space reports the updated project.
    call.mockClear()
    rememberProject('ws-a', 'p-beta')
    expect(call).toHaveBeenCalledWith('workspace_focus', ['ws-a', 'p-beta'])

    // 4. Switching back to Main reports (null, lastProject('main')).
    call.mockClear()
    switchSpace(MAIN_ID)
    expect(call).toHaveBeenCalledWith('workspace_focus', [null, null])

    // 5. Errors from workspace_focus are swallowed (fire-and-forget).
    call.mockRejectedValueOnce(new Error('network down'))
    expect(() => switchSpace('ws-a')).not.toThrow()
    await Promise.resolve()
  } finally {
    conn.setState({
      state: 'connecting',
      client: null,
      discovery: disconnected(),
    })
  }
})

test('stale syncSpacesForEngine response is dropped after createSpace+switchSpace and after a newer fetch (M4)', async () => {
  let resolveStaleList!: (rows: Workspace[]) => void
  const staleListPromise = new Promise<Workspace[]>((resolve) => {
    resolveStaleList = resolve
  })
  const createdWs = makeWs({ id: 'ws-new', name: 'Fresh', sort_key: 'a', projects: ['alpha'] })

  let listCalls = 0
  const call = vi.fn(async (method: string) => {
    if (method === 'workspaces_list') {
      listCalls += 1
      if (listCalls === 1) return staleListPromise
      return [createdWs]
    }
    if (method === 'workspace_create') return createdWs
    return undefined
  })
  const caller: RpcCaller = { call: call as RpcCaller['call'] }

  // 1. Start sync #1 (in-flight).
  const staleSync = syncSpacesForEngine('local', caller)

  // 2. While sync #1 is in-flight, user creates and switches to Fresh.
  await createSpace({ name: 'Fresh', projects: ['alpha'], activate: true }, caller)
  expect(usePanes.getState().activeWorkspaceId).toBe('ws-new')

  // 3. Stale sync #1 resolves with an older empty list — MUST be dropped!
  resolveStaleList([])
  await staleSync

  expect(usePanes.getState().activeWorkspaceId).toBe('ws-new')
  expect(usePanes.getState().workspaces.some((w) => w.id === 'ws-new')).toBe(true)
  expect(useNotices.getState().history).toHaveLength(0)

  // 4. Overlapping sync fetches: older fetch resolving after newer fetch is also dropped.
  let resolveSlowFetch!: (rows: Workspace[]) => void
  const slowFetchPromise = new Promise<Workspace[]>((resolve) => {
    resolveSlowFetch = resolve
  })
  const newerWs = makeWs({ id: 'ws-newer', name: 'Newer', sort_key: 'b', projects: ['beta'] })
  let fetchSeq = 0
  const overlapCaller: RpcCaller = {
    call: vi.fn(async (method: string) => {
      if (method === 'workspaces_list') {
        fetchSeq += 1
        return fetchSeq === 1 ? slowFetchPromise : [createdWs, newerWs]
      }
      return undefined
    }) as RpcCaller['call'],
  }

  const slow = syncSpacesForEngine('local', overlapCaller)
  const fast = syncSpacesForEngine('local', overlapCaller)
  await fast
  expect(usePanes.getState().workspaces.some((w) => w.id === 'ws-newer')).toBe(true)

  resolveSlowFetch([createdWs])
  await slow
  // Slow response must not overwrite the newer response.
  expect(usePanes.getState().workspaces.some((w) => w.id === 'ws-newer')).toBe(true)
})

test('legacy migration prefers existing v2 bucket.spaces[rec.id] layout over frozen legacy rec.layout (m10)', async () => {
  tiling(['legacy-chat'])
  const frozenLegacyDoc = usePanes.getState().ws!.getDocument()
  untile()
  tiling(['fresh-v2-chat'])
  const freshV2Doc = usePanes.getState().ws!.getDocument()
  untile()

  localStorage.setItem(
    WORKSPACES_STORAGE_KEY,
    JSON.stringify({
      version: VERSION,
      activeId: 'legacy-ws',
      workspaces: [
        { id: 'main', name: 'Main', layout: null },
        { id: 'legacy-ws', name: 'Client A', layout: frozenLegacyDoc, route: '/old' },
      ],
    }),
  )
  // Simulate pre-migration v2 edits saved under the legacy id before connecting to server.
  localStorage.setItem(
    WORKSPACE_LAYOUTS_V2_KEY,
    JSON.stringify({
      version: 2,
      byEngine: {
        local: {
          activeId: 'legacy-ws',
          migrated: false,
          spaces: {
            'legacy-ws': { layout: freshV2Doc, route: '/fresh', lastProject: 'acme' },
          },
        },
      },
    }),
  )
  hydrateWorkspaces('local')

  const serverWs = makeWs({ id: 'srv-client-a', name: 'Client A', sort_key: 'a', projects: ['acme'] })
  const caller: RpcCaller = {
    call: vi.fn(async (method: string) => {
      if (method === 'workspaces_list') return [serverWs]
      return undefined
    }) as RpcCaller['call'],
  }

  await syncSpacesForEngine('local', caller)

  const v2 = readLayoutsV2()
  expect(v2.byEngine.local?.migrated).toBe(true)
  expect(v2.byEngine.local?.spaces['legacy-ws']).toBeUndefined()
  expect(Object.keys(v2.byEngine.local!.spaces['srv-client-a']!.layout!.views)).toEqual(['fresh-v2-chat'])
  expect(v2.byEngine.local!.spaces['srv-client-a']!.route).toBe('/fresh')
  expect(v2.byEngine.local!.spaces['srv-client-a']!.lastProject).toBe('acme')
})

test('remote delete of active Space carries live draft:* panes into Main layout (M7)', async () => {
  // Start in Main with an existing chat pane.
  tiling(['main-chat'])
  const wsA = makeWs({ id: 'ws-a', name: 'Alpha', sort_key: 'a', projects: ['p-alpha'] })
  let serverState: Workspace[] = [wsA]
  const caller: RpcCaller = {
    call: vi.fn(async (method: string) => {
      if (method === 'workspaces_list') return serverState
      return undefined
    }) as RpcCaller['call'],
  }

  await syncSpacesForEngine('local', caller)
  switchSpace('ws-a')
  expect(usePanes.getState().activeWorkspaceId).toBe('ws-a')

  // Open an unsent draft pane in Alpha.
  const draftId = newDraft('p-alpha')
  usePanes.getState().show(draftId)
  expect(draftId.startsWith('draft:')).toBe(true)
  expect(usePanes.getState().leaves).toContain(draftId)

  // Alpha is deleted on another device -> sync switches to Main AND carries the draft:* leaf into Main!
  serverState = []
  await syncSpacesForEngine('local', caller)

  expect(usePanes.getState().activeWorkspaceId).toBe(MAIN_ID)
  expect(usePanes.getState().leaves).toContain('main-chat')
  expect(usePanes.getState().leaves).toContain(draftId)
  const v2Main = readLayoutsV2().byEngine.local?.spaces[MAIN_ID]?.layout
  expect(Object.keys(v2Main?.views ?? {})).toEqual(expect.arrayContaining(['main-chat', draftId]))
})

test('MAIN_ID / MAIN_LENS literals match the panes.ts workspace defaults', () => {
  expect(MAIN_ID).toBe(DEFAULT_WORKSPACE_ID)
  expect(MAIN_LENS.name).toBe(DEFAULT_WORKSPACE_NAME)
})
