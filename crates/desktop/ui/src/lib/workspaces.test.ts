import { afterEach, beforeEach, expect, test } from 'vitest'
import {
  applyLayoutOp,
  DEFAULT_WORKSPACE_ID,
  DEFAULT_WORKSPACE_NAME,
  hydrateWorkspaces,
  nextWorkspaceName,
  STORAGE_KEY,
  tileLeaf,
  usePanes,
  VERSION,
  WORKSPACES_STORAGE_KEY,
  workspaceChatLeaves,
  workspacePaneCount,
} from './panes'
import { tiling, untile } from './panes.testing'
import { openTile, tileId } from './tiles'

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
  const created = usePanes.getState().createWorkspace('', { color: '#2563eb' })

  expect(created.name).toBe('Workspace 2')
  expect(created.color).toBe('#2563eb')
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

  expect(usePanes.getState().setWorkspaceColor(mainId, '#16a34a')).toBe(true)
  expect(usePanes.getState().workspaces[0]!.color).toBe('#16a34a')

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
