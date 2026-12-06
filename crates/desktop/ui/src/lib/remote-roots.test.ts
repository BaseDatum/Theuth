import { expect, test } from 'vitest'
import { filterOtherSessions } from '@/components/chat/floating/SessionChip'
import { partitionGraphSessions } from '@/components/tasks/graph/composer-model'
import { projectCounts } from '@/components/projects/queries'
import { sessionPresence } from '@/components/hud/scene/model'
import { workspaceTarget } from '@/components/sidebar/Rail'
import { buildRows } from '@/components/sidebar/SessionList'
import { MESH, NOW, summary } from './remote-roots-fixture'
import { foldMirrored, isRootChat, mirrorsOf, openTarget, treeRowOf } from './remote-roots'
import { rootOf, subtrees } from './session-tree'

const roots = (rows = MESH) => rows.filter((s) => isRootChat(s, rows)).map((s) => s.id)
const listed = (rows = MESH, open: string[] = []) => buildRows(rows, open).flatMap((r) => ('session' in r ? [r.session.id] : []))

test('isRootChat: the remote root a listed proxy points at is mirrored, not a root; ordinary roots, proxies and children are unchanged', () => {
  expect(roots()).toEqual(['parent', 'plain', 'orphan'])
  expect(mirrorsOf(MESH).roots.get('remote')?.id).toBe('proxy')
  expect(isRootChat(MESH[0]!, MESH)).toBe(true)
  expect(isRootChat(MESH[2]!, MESH)).toBe(false)
})

test('a proxy whose remote root is not listed stays a child; a remote root with no listed proxy stays a root, exactly once', () => {
  expect(roots(MESH.filter((s) => s.id !== 'remote'))).toEqual(['parent', 'plain', 'orphan'])
  expect(roots(MESH.filter((s) => s.id !== 'proxy'))).toEqual(['parent', 'plain', 'remote', 'orphan'])
  expect(openTarget('lonely-proxy', MESH)).toBe('lonely-proxy')
  expect(listed(MESH.filter((s) => s.id !== 'proxy')).filter((id) => id === 'remote')).toEqual(['remote'])
})

test('the merged row opens the remote root when it is listed, the proxy otherwise', () => {
  expect(openTarget('proxy', MESH)).toBe('remote')
  expect(openTarget('proxy', MESH.filter((s) => s.id !== 'remote'))).toBe('proxy')
  expect(openTarget('local-child', MESH)).toBe('local-child')
})

test('the list is analysed once per list identity, and a proxy never claims a non-root or itself', () => {
  expect(mirrorsOf(MESH)).toBe(mirrorsOf(MESH))
  const chained = [summary({ id: 'a' }), summary({ id: 'b', parent: 'a', remote_session: 'c' }), summary({ id: 'c', parent: 'a' }), summary({ id: 'self', parent: 'a', remote_session: 'self' })]
  expect(roots(chained)).toEqual(['a'])
})

test('rootOf and subtrees follow the mirror: the remote root and its children belong to the parent’s tree', () => {
  expect(rootOf(MESH, 'remote')).toBe('parent')
  expect(rootOf(MESH, 'grand')).toBe('parent')
  expect(treeRowOf('remote', MESH)).toBe('proxy')
  expect(subtrees(MESH).get('parent')?.map((s) => s.id).sort()).toEqual(['grand', 'local-child', 'lonely-proxy', 'proxy'])
  expect(subtrees(MESH).has('remote')).toBe(false)
  const kids = foldMirrored(new Map([['remote', [{ id: 'grand' }]], ['parent', [{ id: 'proxy' }]]]), MESH)
  expect(kids.get('proxy')).toEqual([{ id: 'grand' }])
  expect(kids.has('remote')).toBe(false)
})

// SessionList: the sidebar's chat rows.
test('SessionList buildRows: the child shows once, under its parent — the remote root is no chat row; the orphan root still is', () => {
  expect([...listed()].sort()).toEqual(['orphan', 'parent', 'plain'])
  // Opening the remote root opens the parent's tree.
  const rows = buildRows(MESH, ['remote'])
  expect(rows.some((r) => 'tree' in r && r.tree === 'parent')).toBe(true)
  expect(rows.some((r) => 'tree' in r && r.tree === 'remote')).toBe(false)
})

// Other root-filter sites.
test('SessionChip filterOtherSessions, the task-graph composer and project counts take the same rule', () => {
  expect(filterOtherSessions(MESH, new Set()).map((s) => s.session).sort()).toEqual(['orphan', 'parent', 'plain'])
  expect(partitionGraphSessions(MESH, null, 8).recent.map((s) => s.session).sort()).toEqual(['orphan', 'parent', 'plain'])
  const labelled = MESH.map((s) => ({ ...s, project: 'p' }))
  expect(projectCounts(labelled, [], [])).toEqual({ p: { chats: 3, tasks: 0, notes: 0 } })
})

test('the HUD presence and the rail’s workspace target do not offer the mirrored root as a chat', () => {
  const fresh = MESH.map((s) => ({ ...s, updated_at: new Date(NOW - 60_000).toISOString() }))
  expect(sessionPresence(fresh, NOW).map((r) => r.s.id).sort()).toEqual(['orphan', 'parent', 'plain'])
  // Its children count under the parent, once.
  expect(sessionPresence(fresh, NOW).find((r) => r.s.id === 'parent')?.children.map((c) => c.id)).toContain('grand')
  const newest = [summary({ id: 'old', updated_at: '2026-01-01T00:00:00Z' }), ...MESH.filter((s) => s.id === 'proxy' || s.id === 'remote' || s.id === 'parent')]
  expect(workspaceTarget({ leaves: [], focused: null, stored: [], sessions: newest.filter((s) => s.id !== 'parent') })).toBe('old')
})
