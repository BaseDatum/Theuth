import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { LayoutNode, WorkspaceHandle } from '@danfessler/trellis'
import { useEngines } from '@/link/engines'
import { registerSpaceNavigate } from '@/lib/space-route'
import { tiling, untile } from './panes.testing'
import {
  activePaneLeaf,
  hydrateWorkspaces,
  openTabInActivePane,
  readLayoutsV2,
  STORAGE_KEY,
  tileLeaf,
  usePanes,
  WORKSPACE_LAYOUTS_V2_KEY,
  WORKSPACES_STORAGE_KEY,
} from './panes'
import { tileId } from './tiles'

const shape = (ws: WorkspaceHandle, n: LayoutNode | null | undefined = ws.getDocument().root): string => {
  if (!n) return ''
  if (n.kind === 'panel') return n.views.length < 2 ? n.views.join('') : n.views.map((v) => (v === n.selected ? `${v}*` : v)).join('|')
  if (n.kind === 'stage') return shape(ws, n.child)
  return `${n.axis}(${n.children.map((c) => shape(ws, c)).join(', ')})`
}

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

test('Space layout memory: A -> B -> A restores every pane, all tabs, the active tab in each pane, and the focused pane', () => {
  const navigate = vi.fn()
  const unregister = registerSpaceNavigate(navigate)
  try {
    const ws = tiling(['a1'])
    // Space A (Main): panel 1 has 3 tabs with the 2nd active; panel 2 split right with 2 tabs and 2nd active.
    openTabInActivePane({ kind: 'chat', session: 'a2' })
    openTabInActivePane({ kind: 'chat', session: 'a3' })
    expect(shape(ws)).toBe('a1|a2|a3*')
    // Activate the 2nd tab (a2).
    openTabInActivePane({ kind: 'chat', session: 'a2' })
    expect(shape(ws)).toBe('a1|a2*|a3')
    expect(usePanes.getState()).toMatchObject({ focused: 'a2', selected: 'a2' })

    // Create Space B (first time opened -> default empty layout).
    const spaceB = usePanes.getState().createWorkspace('Space B')
    expect(shape(ws)).toBe('')
    expect(usePanes.getState().leaves).toEqual([])
    expect(usePanes.getState().focused).toBeNull()

    // Populate Space B with 2 tabs, first active.
    usePanes.getState().place('', 'b1', 'right')
    openTabInActivePane({ kind: 'chat', session: 'b2' })
    openTabInActivePane({ kind: 'chat', session: 'b1' })
    expect(shape(ws)).toBe('b1*|b2')
    expect(usePanes.getState()).toMatchObject({ focused: 'b1', selected: 'b1' })

    // Switch B -> A: Space A restores all 3 tabs with a2 (the 2nd tab) still active and focused,
    // and the space navigator routes to a2 (not a1).
    navigate.mockClear()
    usePanes.getState().switchWorkspaceByIndex(0)
    expect(shape(ws)).toBe('a1|a2*|a3')
    expect(usePanes.getState()).toMatchObject({ focused: 'a2', selected: 'a2' })
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'a2' } })

    // Switch A -> B: Space B restores b1*|b2 with b1 active.
    navigate.mockClear()
    usePanes.getState().switchWorkspace(spaceB.id)
    expect(shape(ws)).toBe('b1*|b2')
    expect(usePanes.getState()).toMatchObject({ focused: 'b1', selected: 'b1' })
    expect(navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'b1' } })

    // Closing a tab in Space B updates only Space B's memory; Space A stays untouched.
    usePanes.getState().close('b2')
    expect(shape(ws)).toBe('b1')
    usePanes.getState().switchWorkspaceByIndex(0)
    expect(shape(ws)).toBe('a1|a2*|a3')
    expect(usePanes.getState()).toMatchObject({ focused: 'a2', selected: 'a2' })

    // Multi-pane focus memory: split a second pane in Space A, focus it, switch A -> B -> A.
    usePanes.getState().place('a2', 'a4', 'right')
    openTabInActivePane({ kind: 'chat', session: 'a5' })
    expect(shape(ws)).toBe('x(a1|a2*|a3, a4|a5*)')
    expect(usePanes.getState()).toMatchObject({ focused: 'a5', selected: 'a5' })
    usePanes.getState().switchWorkspace(spaceB.id)
    expect(shape(ws)).toBe('b1')
    usePanes.getState().switchWorkspaceByIndex(0)
    expect(shape(ws)).toBe('x(a1|a2*|a3, a4|a5*)')
    expect(usePanes.getState()).toMatchObject({ focused: 'a5', selected: 'a5' })
  } finally {
    unregister()
  }
})

test('Space layout memory persists tabs, active tab, and focused/selected pane across an app restart round-trip', () => {
  const ws = tiling(['a1'])
  openTabInActivePane({ kind: 'chat', session: 'a2' })
  openTabInActivePane({ kind: 'chat', session: 'a3' })
  openTabInActivePane({ kind: 'chat', session: 'a2' })
  expect(shape(ws)).toBe('a1|a2*|a3')

  const spaceB = usePanes.getState().createWorkspace('Work')
  usePanes.getState().place('', 'b1', 'right')
  openTabInActivePane({ kind: 'view', path: '/tasks', title: 'Tasks' })
  const tasksLeaf = tileLeaf(tileId('view', '', '/tasks'))
  expect(shape(ws)).toBe(`b1|${tasksLeaf}*`)
  expect(usePanes.getState()).toMatchObject({ focused: 'b1', selected: tasksLeaf })

  // Switch back to Main so Main is active with a2 selected, then simulate a full app restart.
  usePanes.getState().switchWorkspaceByIndex(0)
  expect(shape(ws)).toBe('a1|a2*|a3')
  expect(usePanes.getState()).toMatchObject({ focused: 'a2', selected: 'a2' })

  // Verify persisted v2 payload carries focused/selected for both spaces.
  const persisted = readLayoutsV2()
  expect(persisted.byEngine.local?.spaces.main).toMatchObject({ focused: 'a2', selected: 'a2' })
  expect(persisted.byEngine.local?.spaces[spaceB.id]).toMatchObject({ focused: 'b1', selected: tasksLeaf })

  // Simulate app restart: tear down Trellis, clear in-memory store, rehydrate from localStorage, remount Trellis.
  untile()
  const reloaded = hydrateWorkspaces()
  expect(reloaded.activeId).toBe('main')
  expect(usePanes.getState()).toMatchObject({ focused: 'a2', selected: 'a2' })

  const ws2 = tiling([], { persisted: true })
  expect(shape(ws2)).toBe('a1|a2*|a3')
  expect(usePanes.getState()).toMatchObject({ focused: 'a2', selected: 'a2' })

  // Switching to Work after restart also restores Work's exact active view tab (Tasks) and focused chat (b1).
  usePanes.getState().switchWorkspace(spaceB.id)
  expect(shape(ws2)).toBe(`b1|${tasksLeaf}*`)
  expect(usePanes.getState()).toMatchObject({ focused: 'b1', selected: tasksLeaf })
})

test('openTabInActivePane adds a new tab without replacing, focuses without duplicating if already open, and returns null when no pane is open', () => {
  // No pane open -> returns null (caller keeps old behaviour).
  expect(activePaneLeaf()).toBeNull()
  expect(openTabInActivePane({ kind: 'chat', session: 'c1' })).toBeNull()

  // Empty mounted workspace -> still no pane open -> returns null.
  const emptyWs = tiling([])
  expect(activePaneLeaf()).toBeNull()
  expect(openTabInActivePane({ kind: 'view', path: '/agents', title: 'Agents' })).toBeNull()
  expect(shape(emptyWs)).toBe('')

  // Active pane -> adds new tabs (chat + view + note) in that pane without replacing existing content.
  const ws = tiling(['c1'])
  expect(openTabInActivePane({ kind: 'chat', session: 'c2' })).toBe('c2')
  expect(shape(ws)).toBe('c1|c2*')
  expect(usePanes.getState()).toMatchObject({ focused: 'c2', selected: 'c2' })

  const agentsLeaf = openTabInActivePane({ kind: 'view', path: '/agents', title: 'Agents' })!
  expect(agentsLeaf).toBe(tileLeaf(tileId('view', '', '/agents')))
  expect(shape(ws)).toBe(`c1|c2|${agentsLeaf}*`)
  expect(usePanes.getState()).toMatchObject({ focused: 'c2', selected: agentsLeaf })

  const noteLeaf = openTabInActivePane({ kind: 'tile', tileKind: 'note', key: 'n1', props: { doc: 'n1', title: 'Spec' }, title: 'Spec' })!
  expect(shape(ws)).toBe(`c1|c2|${agentsLeaf}|${noteLeaf}*`)

  // Picking something already open as a tab in that pane focuses it with NO duplicate.
  expect(openTabInActivePane({ kind: 'chat', session: 'c1' })).toBe('c1')
  expect(shape(ws)).toBe(`c1*|c2|${agentsLeaf}|${noteLeaf}`)
  expect(usePanes.getState().leaves).toHaveLength(4)

  expect(openTabInActivePane({ kind: 'view', path: '/agents', title: 'Agents' })).toBe(agentsLeaf)
  expect(shape(ws)).toBe(`c1|c2|${agentsLeaf}*|${noteLeaf}`)
  expect(usePanes.getState().leaves).toHaveLength(4)
})
