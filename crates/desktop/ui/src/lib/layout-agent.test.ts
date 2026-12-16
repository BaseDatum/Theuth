import { afterEach, expect, test, vi } from 'vitest'
import type { SplitNode } from '@danfessler/trellis'
import { openViewFromCard } from '@/components/tiles/open'
import { viewCardPath } from '@/components/whiteboard/view-card'
import { usePeek } from './cross-space'
import { installLayoutAgent, LAYOUT_REQUESTED_TOPIC, LAYOUT_RESOLVED_TOPIC } from './layout-agent'
import {
  applyLayoutOp,
  DEFAULT_WORKSPACE_ID,
  DEFAULT_WORKSPACE_NAME,
  hasPendingDrop,
  serializeLayout,
  tileLeaf,
  usePanes,
  type WorkspaceRecord,
} from './panes'
import { tiling, untile } from './panes.testing'
import { queryKeys } from './rpc'
import { tileId } from './tiles'
import { availableViews, validateViewPath, viewTitle } from './view-title'
import { useConnection } from '@/store/connection'
import { active as activeScope } from '@/store/engine-scope'
import { dispatch } from '@/store/sessions'

afterEach(() => {
  untile()
  useConnection.setState({ api: null })
  usePeek.setState({ peek: null, previousSpaceId: null, previousSpaceName: null })
  activeScope().qc.clear()
})

test('viewTitle derives clean human titles from route paths and respects explicit overrides', () => {
  expect(viewTitle('/tasks')).toBe('Tasks')
  expect(viewTitle('/tasks/t-1')).toBe('Tasks')
  expect(viewTitle('/projects')).toBe('Projects')
  expect(viewTitle('/projects/theuth')).toBe('Projects')
  expect(viewTitle('/notebooks')).toBe('Notebooks')
  expect(viewTitle('/notes')).toBe('Notes')
  expect(viewTitle('/agents')).toBe('Agents')
  expect(viewTitle('/routines')).toBe('Routines')
  expect(viewTitle('/meetings')).toBe('Meetings')
  expect(viewTitle('/meetings/new')).toBe('Meeting')
  expect(viewTitle('/knowledge')).toBe('Knowledge')
  expect(viewTitle('/skills')).toBe('Skills')
  expect(viewTitle('/artifacts')).toBe('Artifacts')
  expect(viewTitle('/whiteboards/wb-1')).toBe('Whiteboards')
  expect(viewTitle('/autoresearch')).toBe('Autoresearch')
  expect(viewTitle('/attention')).toBe('Inbox')
  expect(viewTitle('/costs')).toBe('Costs')
  expect(viewTitle('/settings/appearance')).toBe('Settings')
  expect(viewTitle('/secrets')).toBe('Vault')
  expect(viewTitle('/vault')).toBe('Vault')
  expect(viewTitle('/whiteboards/wb-1', 'Q4 Roadmap')).toBe('Q4 Roadmap')
})

test('serializeLayout reports workspace state, panes, panel membership, and layout tree', () => {
  tiling(['a'])
  const opened = applyLayoutOp({ op: 'open_view', path: '/tasks' }, 'a')
  expect(opened.kind).toBe('done')

  const snap = serializeLayout('/c/a')
  expect(snap.active_route).toBe('/c/a')
  expect(snap.workspace_mounted).toBe(true)
  expect(snap.focused).toBe('a')
  expect(snap.tree).not.toBeNull()
  const tasksLeaf = tileLeaf(tileId('view', '', '/tasks'))
  expect(snap.panes).toEqual([
    expect.objectContaining({ id: 'a', kind: 'chat', session: 'a', active_in_panel: true, tab_index: 0 }),
    expect.objectContaining({
      id: tasksLeaf,
      kind: 'tile:view',
      title: 'Tasks',
      path: '/tasks',
      session: '',
      active_in_panel: true,
      tab_index: 0,
    }),
  ])
})

test('applyLayoutOp: open_view creates, reuses, selects without stealing focus, and rejects invalid paths', () => {
  const ws = tiling(['a'])
  const bad = applyLayoutOp({ op: 'open_view', path: 'https://evil.example' }, 'a')
  expect(bad.kind).toBe('failed')
  const traversal = applyLayoutOp({ op: 'open_view', path: '/tasks/../secrets' }, 'a')
  expect(traversal.kind).toBe('failed')

  const r1 = applyLayoutOp({ op: 'open_view', path: '/tasks', focus: true }, 'a')
  const tasksLeaf = tileLeaf(tileId('view', '', '/tasks'))
  expect(r1).toEqual({ kind: 'done', result: { pane: tasksLeaf, path: '/tasks', title: 'Tasks', reused: false } })
  // Standing invariant: focused always stays a chat leaf; frames are selected-only.
  expect(usePanes.getState().focused).toBe('a')
  expect(usePanes.getState().selected).toBe(tasksLeaf)

  const r2 = applyLayoutOp({ op: 'open_view', path: '/tasks', title: 'Sprint Tasks' }, 'a')
  expect(r2).toEqual({ kind: 'done', result: { pane: tasksLeaf, path: '/tasks', title: 'Sprint Tasks', reused: true } })
  expect(ws.getDocument().views[tasksLeaf]?.params).toMatchObject({ props: { path: '/tasks', title: 'Sprint Tasks' } })
})

test('applyLayoutOp: close closes panes and refuses closing the last remaining pane', () => {
  const navigate = vi.fn()
  tiling(['a'])
  expect(applyLayoutOp({ op: 'close', pane: 'a' }, 'a', navigate)).toEqual({
    kind: 'failed',
    reason: 'cannot close the last remaining pane',
  })

  applyLayoutOp({ op: 'open_view', path: '/costs' }, 'a', navigate)
  const costsLeaf = tileLeaf(tileId('view', '', '/costs'))
  expect(applyLayoutOp({ op: 'close', pane: costsLeaf }, 'a', navigate)).toEqual({
    kind: 'done',
    result: { closed: costsLeaf },
  })
  expect(usePanes.getState().leaves).toEqual(['a'])
  expect(applyLayoutOp({ op: 'close', pane: 'missing' }, 'a', navigate).kind).toBe('failed')
})

test('applyLayoutOp: focus navigates chats and selects frames without moving chat focus', () => {
  const navigate = vi.fn()
  tiling(['a', 'b'])
  applyLayoutOp({ op: 'open_view', path: '/notes' }, 'a', navigate)
  const notesLeaf = tileLeaf(tileId('view', '', '/notes'))

  expect(applyLayoutOp({ op: 'focus', pane: notesLeaf }, 'a', navigate)).toEqual({
    kind: 'done',
    result: { focused: notesLeaf },
  })
  expect(usePanes.getState().focused).toBe('a')
  expect(usePanes.getState().selected).toBe(notesLeaf)
  expect(navigate).not.toHaveBeenCalled()

  expect(applyLayoutOp({ op: 'focus', pane: 'b' }, 'a', navigate)).toEqual({
    kind: 'done',
    result: { focused: 'b' },
  })
  expect(usePanes.getState().focused).toBe('b')
  expect(usePanes.getState().selected).toBe('b')
  expect(navigate).toHaveBeenCalledWith('/c/b')
})

test('applyLayoutOp: move splits or tabs tiles, but refuses tabbing two chat leaves together', () => {
  const ws = tiling(['a', 'b'])
  // Standing invariant: chat tabs are user-only.
  expect(applyLayoutOp({ op: 'move', pane: 'b', target: 'a', edge: 'tab' }, 'a')).toEqual({
    kind: 'failed',
    reason: 'chat tabs are user-only; split instead of tabbing chats together',
  })

  // Splitting chats is allowed.
  expect(applyLayoutOp({ op: 'move', pane: 'b', target: 'a', edge: 'bottom' }, 'a')).toEqual({
    kind: 'done',
    result: { moved: 'b', target: 'a', edge: 'bottom' },
  })

  // Tabbing a view tile onto a chat (or another tile) is allowed.
  applyLayoutOp({ op: 'open_view', path: '/tasks' }, 'a')
  const tasksLeaf = tileLeaf(tileId('view', '', '/tasks'))
  expect(applyLayoutOp({ op: 'move', pane: tasksLeaf, target: 'a', edge: 'tab' }, 'a')).toEqual({
    kind: 'done',
    result: { moved: tasksLeaf, target: 'a', edge: 'tab' },
  })
  expect(ws.view(tasksLeaf)!.panelId).toBe(ws.view('a')!.panelId)
})

test('applyLayoutOp: resize updates split weights and rejects invalid shares or unsplit layouts', () => {
  const ws = tiling(['a'])
  expect(applyLayoutOp({ op: 'resize', pane: 'a', share: 0.4 }, 'a').kind).toBe('failed')

  applyLayoutOp({ op: 'open_view', path: '/tasks' }, 'a')
  const tasksLeaf = tileLeaf(tileId('view', '', '/tasks'))

  expect(applyLayoutOp({ op: 'resize', pane: tasksLeaf, share: 0 }, 'a').kind).toBe('failed')
  expect(applyLayoutOp({ op: 'resize', pane: tasksLeaf, share: 1 }, 'a').kind).toBe('failed')

  const res = applyLayoutOp({ op: 'resize', pane: tasksLeaf, share: 0.35 }, 'a')
  expect(res).toEqual({ kind: 'done', result: { resized: tasksLeaf, share: 0.35 } })
  const root = ws.getDocument().root as SplitNode
  expect(root.kind).toBe('split')
  expect(root.weights[0]).toBeCloseTo(0.65, 5)
  expect(root.weights[1]).toBeCloseTo(0.35, 5)
})

test('applyLayoutOp: open_view when workspace is unmounted queues pendingDrop and navigates to session', () => {
  untile()
  const navigate = vi.fn()
  const res = applyLayoutOp({ op: 'open_view', path: '/costs', placement: 'right' }, 's1', navigate)
  const costsLeaf = tileLeaf(tileId('view', '', '/costs'))
  expect(res).toEqual({ kind: 'done', result: { pane: costsLeaf, path: '/costs', title: 'Costs', reused: false } })
  expect(navigate).toHaveBeenCalledWith('/c/s1')
  expect(hasPendingDrop()).toBe(true)

  // Mounting workspace flushes the queued open_view.
  tiling(['s1'])
  expect(hasPendingDrop()).toBe(false)
  expect(usePanes.getState().leaves).toEqual(['s1', costsLeaf])
})

test('installLayoutAgent subscribes to layout events, replies via answer_layout_command, and deduplicates until resolved', () => {
  tiling(['a'])
  const answer = vi.fn(async () => true)
  useConnection.setState({ api: { answer_layout_command: answer } as unknown as ReturnType<typeof useConnection.getState>['api'] })
  const navigate = vi.fn()
  const off = installLayoutAgent(navigate, () => '/c/a')
  try {
    const req = {
      key: LAYOUT_REQUESTED_TOPIC,
      event: { type: 'LayoutCommandRequested', id: 'call-1', session: 'a', op: { op: 'list' } },
    }
    dispatch([req as never])
    expect(answer).toHaveBeenCalledTimes(1)
    expect(answer).toHaveBeenLastCalledWith(
      'call-1',
      expect.objectContaining({ kind: 'done', result: expect.objectContaining({ active_route: '/c/a', focused: 'a' }) }),
      'a',
    )

    // Duplicate delivery while unresolved is ignored.
    dispatch([req as never])
    expect(answer).toHaveBeenCalledTimes(1)

    // Once resolved, the id is cleared from the handled set.
    dispatch([{ key: LAYOUT_RESOLVED_TOPIC, event: { type: 'LayoutCommandResolved', id: 'call-1' } } as never])
    dispatch([req as never])
    expect(answer).toHaveBeenCalledTimes(2)
  } finally {
    off()
  }
})

test('availableViews lists built-in views with detail_templates and serializeLayout exposes available_views', () => {
  const views = availableViews()
  const paths = views.map((v) => v.path)
  for (const p of [
    '/attention',
    '/agents',
    '/projects',
    '/tasks',
    '/tasks/graph',
    '/routines',
    '/autoresearch',
    '/library?type=artifact',
    '/knowledge',
    '/skills',
    '/notes',
    '/whiteboards',
    '/notebooks',
    '/meetings',
    '/meetings/new',
    '/secrets',
    '/costs',
    '/settings/appearance',
  ]) {
    expect(paths).toContain(p)
  }
  const settings = views.find((v) => v.path === '/settings/appearance')
  expect(settings?.detail_template).toBe('/settings/<tab>')
  const tasks = views.find((v) => v.path === '/tasks')
  expect(tasks?.detail_template).toBe('/tasks/<id>')
  const knowledge = views.find((v) => v.path === '/knowledge')
  expect(knowledge?.detail_template).toBe('/knowledge/<concept>')
  const chatSession = views.find((v) => v.path === '/c/<session_id>')
  expect(chatSession?.detail_template).toBe('/c/<session_id>')
  const vault = views.find((v) => v.path === '/secrets')
  expect(vault).toMatchObject({ title: 'Vault', group: 'vault' })

  tiling(['a'])
  const snap = serializeLayout('/c/a')
  expect(snap.available_views.length).toBeGreaterThanOrEqual(18)
  expect(snap.available_views.some((v) => v.path === '/tasks')).toBe(true)
  expect(snap.available_views.some((v) => v.detail_template === '/c/<session_id>')).toBe(true)
})

test('validateViewPath accepts known top-level and parameterized routes and rejects unknown paths with a hint', () => {
  for (const valid of [
    '/c/01a1da63-45bb-7219-9a5e-529e7e61b8d4',
    '/projects',
    '/projects/my%20app',
    '/tasks',
    '/tasks/t-123',
    '/tasks/graph',
    '/notebooks',
    '/notebooks/nb-1',
    '/notes/n-1',
    '/agents/ops',
    '/agents/ops/memory',
    '/agents/new',
    '/routines/nightly',
    '/routines/nightly/runs',
    '/routines/nightly/graph',
    '/routines/new',
    '/meetings/m-1',
    '/meetings/new',
    '/meetings/briefs',
    '/autoresearch/study-1',
    '/autoresearch/new',
    '/whiteboards/wb-1',
    '/knowledge/facts/my-fact',
    '/artifacts/call-1',
    '/attention/att-1',
    '/skills/pdf',
    '/sources/src-1',
    '/settings/appearance',
    '/secrets',
    '/vault',
    '/costs?range=7d',
  ]) {
    expect(validateViewPath(valid)).toEqual({ ok: true, normalized: valid })
  }

  expect(validateViewPath('/tasks/')).toEqual({ ok: true, normalized: '/tasks' })
  expect(validateViewPath('/sessions/01a1da63-45bb-7219-9a5e-529e7e61b8d4')).toEqual({
    ok: true,
    normalized: '/c/01a1da63-45bb-7219-9a5e-529e7e61b8d4',
  })
  expect(validateViewPath('/session/01a1da63-45bb-7219-9a5e-529e7e61b8d4/')).toEqual({
    ok: true,
    normalized: '/c/01a1da63-45bb-7219-9a5e-529e7e61b8d4',
  })

  for (const invalid of [
    '/does-not-exist',
    '/tasks/a/b/c',
    '/c',
    '/c/',
    '/sessions',
    '/session',
    '/c/session-1/extra',
    '/sessions/session-1/extra',
    'tasks',
    '/tasks/../secrets',
    'https://example.com',
  ]) {
    const res = validateViewPath(invalid)
    expect(res.ok).toBe(false)
    if (!res.ok) {
      expect(res.reason).toContain(`unknown view path '${invalid}'`)
      expect(res.reason).toContain('pane_list()')
      expect(res.reason).toContain('available_views')
      expect(res.reason).toContain('/c/<session_id>')
    }
  }
})

test('applyLayoutOp: open_view rejects unknown view paths so agents never open a 404 pane', () => {
  tiling(['a'])
  const res = applyLayoutOp({ op: 'open_view', path: '/does-not-exist' }, 'a')
  expect(res.kind).toBe('failed')
  if (res.kind === 'failed') {
    expect(res.reason).toContain("unknown view path '/does-not-exist'")
    expect(res.reason).toContain('available_views')
  }
  expect(usePanes.getState().leaves).toEqual(['a'])
})

test('openViewFromCard: a new view joins the views panel, an open one is revealed; nothing closes, a stale replace target is ignored', () => {
  tiling(['a'])
  const tasks = openViewFromCard({ path: '/tasks' }, { session: 'a' })
  expect(tasks).toBe(tileLeaf(tileId('view', '', '/tasks')))
  usePanes.getState().select(tasks!)
  const costs = openViewFromCard({ path: '/costs' }, { session: 'a' })
  expect(usePanes.getState().leaves).toEqual(['a', tasks, costs])
  expect(usePanes.getState()).toMatchObject({ focused: 'a', selected: costs })
  expect(openViewFromCard({ path: '/tasks' }, { placement: 'replace', target: 'gone' })).toBe(tasks)
  expect(usePanes.getState().leaves).toEqual(['a', tasks, costs])
  expect(usePanes.getState().selected).toBe(tasks)
})

test('applyLayoutOp: open_view handles /decks and /decks/<id> both mounted and unmounted', () => {
  expect(validateViewPath('/decks')).toEqual({ ok: true, normalized: '/decks' })
  expect(validateViewPath('/decks/deck-1?section=s1&snapshot=snap-9')).toEqual({
    ok: true,
    normalized: '/decks/deck-1?section=s1&snapshot=snap-9',
  })
  expect(viewTitle('/decks')).toBe('Decks')
  expect(viewTitle('/decks/deck-1', 'Ops Deck')).toBe('Ops Deck')

  // Mounted workspace: opens & reuses Deck tile with explicit title
  const ws = tiling(['a'])
  const deckPath = '/decks/deck-1?section=s1'
  const deckLeaf = tileLeaf(tileId('view', '', deckPath))
  const r1 = applyLayoutOp({ op: 'open_view', path: deckPath, title: 'Ops Deck' }, 'a')
  expect(r1).toEqual({ kind: 'done', result: { pane: deckLeaf, path: deckPath, title: 'Ops Deck', reused: false } })
  expect(ws.getDocument().views[deckLeaf]?.params).toMatchObject({ props: { path: deckPath, title: 'Ops Deck' } })

  const r2 = applyLayoutOp({ op: 'open_view', path: deckPath }, 'a')
  expect(r2).toEqual({ kind: 'done', result: { pane: deckLeaf, path: deckPath, title: 'Decks', reused: true } })

  // Unmounted workspace: stages pending drop and navigates to chat workspace
  untile()
  const navigate = vi.fn()
  const decksLeaf = tileLeaf(tileId('view', '', '/decks'))
  const unmounted = applyLayoutOp({ op: 'open_view', path: '/decks' }, 'a', navigate)
  expect(unmounted).toEqual({ kind: 'done', result: { pane: decksLeaf, path: '/decks', title: 'Decks', reused: false } })
  expect(hasPendingDrop()).toBe(true)
  expect(navigate).toHaveBeenCalledWith('/c/a')
})

test('applyLayoutOp: open_view opens chat sessions beside calling chat, normalises aliases, reuses open pane, and respects replace', () => {
  const navigate = vi.fn()
  const sid = '01a1da63-45bb-7219-9a5e-529e7e61b8d4'
  const other = '01a22c38-c785-7673-a10c-a1e493cda27a'
  const ws = tiling(['a'])
  usePanes.getState().select('a')

  // Opening via /sessions/<id> normalises to /c/<id>, splits beside calling chat 'a', keeps focus on 'a', and never navigates.
  const r1 = applyLayoutOp({ op: 'open_view', path: `/sessions/${sid}`, title: 'Past chat' }, 'a', navigate)
  expect(r1).toEqual({ kind: 'done', result: { pane: sid, path: `/c/${sid}`, title: 'Past chat', reused: false } })
  expect(usePanes.getState().leaves).toEqual(['a', sid])
  expect(ws.getDocument().views[sid]?.type).toBe('chat')
  expect(usePanes.getState().focused).toBe('a')
  expect(usePanes.getState().selected).toBe('a')
  expect(navigate).not.toHaveBeenCalled()

  // Reopening via /c/<id> or /session/<id> reuses the existing pane; focus: true selects without navigating away from 'a'.
  const r2 = applyLayoutOp({ op: 'open_view', path: `/session/${sid}`, focus: true }, 'a', navigate)
  expect(r2).toEqual({ kind: 'done', result: { pane: sid, path: `/c/${sid}`, title: 'Chat', reused: true } })
  expect(usePanes.getState().leaves).toEqual(['a', sid])
  expect(usePanes.getState().focused).toBe('a')
  expect(usePanes.getState().selected).toBe(sid)
  expect(navigate).not.toHaveBeenCalled()

  // Tabbing onto another chat pane is refused (chat tabs are user-only).
  const badTab = applyLayoutOp({ op: 'open_view', path: `/c/${other}`, placement: 'tab', target: 'a' }, 'a', navigate)
  expect(badTab).toEqual({
    kind: 'failed',
    reason: 'chat tabs are user-only; split instead of tabbing chats together',
  })

  // Explicit placement: replace targeting another pane keeps calling chat 'a' untouched and focused.
  const replaceOther = applyLayoutOp(
    { op: 'open_view', path: `/c/${other}`, placement: 'replace', target: sid },
    'a',
    navigate,
  )
  expect(replaceOther).toEqual({ kind: 'done', result: { pane: other, path: `/c/${other}`, title: 'Chat', reused: false } })
  expect(usePanes.getState().leaves).toEqual(['a', other])
  expect(usePanes.getState().focused).toBe('a')
  expect(navigate).not.toHaveBeenCalled()

  // Explicit placement: replace targeting calling chat 'a' replaces it and updates focus + route.
  const replaceSelf = applyLayoutOp(
    { op: 'open_view', path: `/c/${sid}`, placement: 'replace', target: 'a' },
    'a',
    navigate,
  )
  expect(replaceSelf).toEqual({ kind: 'done', result: { pane: sid, path: `/c/${sid}`, title: 'Chat', reused: false } })
  expect(usePanes.getState().leaves).toEqual([sid, other])
  expect(usePanes.getState().focused).toBe(sid)
  expect(navigate).toHaveBeenCalledWith(`/c/${sid}`)

  // Whiteboard view cards reject chat routes so ViewPicker never embeds a workspace chat.
  expect(viewCardPath(`/c/${sid}`)).toBeNull()
  expect(viewCardPath('/c/<session_id>')).toBeNull()
})

test('applyLayoutOp: open_view for a chat session when unmounted opens beside calling chat once mounted', () => {
  untile()
  const navigate = vi.fn()
  const sid = '01a1da63-45bb-7219-9a5e-529e7e61b8d4'

  const res = applyLayoutOp({ op: 'open_view', path: `/sessions/${sid}`, title: 'History' }, 'a', navigate)
  expect(res).toEqual({ kind: 'done', result: { pane: sid, path: `/c/${sid}`, title: 'History', reused: false } })
  expect(navigate).toHaveBeenCalledWith('/c/a')
  expect(hasPendingDrop()).toBe(true)

  tiling(['a'])
  expect(hasPendingDrop()).toBe(false)
  expect(usePanes.getState().leaves).toEqual(['a', sid])
  expect(usePanes.getState().focused).toBe('a')

  // openViewFromCard reuses the open chat pane and selects it without closing anything.
  expect(openViewFromCard({ path: `/c/${sid}` }, { session: 'a' })).toBe(sid)
  expect(usePanes.getState().leaves).toEqual(['a', sid])
  expect(usePanes.getState().focused).toBe('a')
  expect(usePanes.getState().selected).toBe(sid)
})

test('installLayoutAgent: cross-Space open_view switches to sole matching Space or opens Peek instead of failing with not_in_active_space', () => {
  const spaces: WorkspaceRecord[] = [
    { id: DEFAULT_WORKSPACE_ID, name: DEFAULT_WORKSPACE_NAME, status: 'active', projects: null, layout: null },
    { id: 'sp-alpha', name: 'Alpha', status: 'active', projects: ['alpha'], layout: null },
    { id: 'sp-beta', name: 'Beta', status: 'active', projects: ['beta'], layout: null },
  ]
  tiling(['s-alpha'])
  usePanes.setState({ workspaces: spaces, activeWorkspaceId: 'sp-alpha', focused: 's-alpha' })
  activeScope().qc.setQueryData(queryKeys.sessions, [
    { id: 's-alpha', parent: null, project: 'alpha' },
    { id: 's-beta', parent: null, project: 'beta' },
    { id: 's-unfiled', parent: null, project: null },
  ])
  activeScope().qc.setQueryData(['tasks'], [
    { id: 't-beta', project: 'beta' },
    { id: 't-unfiled', project: null },
  ])

  const answer = vi.fn(async () => true)
  useConnection.setState({
    api: { answer_layout_command: answer } as unknown as ReturnType<typeof useConnection.getState>['api'],
  })
  const navigate = vi.fn()
  const off = installLayoutAgent(navigate, () => '/c/s-alpha')
  try {
    // 1. Opening a session belonging to Unfiled from non-Main Space opens Peek instead of failing with not_in_active_space.
    dispatch([
      {
        key: LAYOUT_REQUESTED_TOPIC,
        event: {
          type: 'LayoutCommandRequested',
          id: 'call-peek-sess',
          session: 's-alpha',
          op: { op: 'open_view', path: '/c/s-unfiled' },
        },
      } as never,
    ])
    expect(answer).toHaveBeenLastCalledWith(
      'call-peek-sess',
      expect.objectContaining({
        kind: 'done',
        result: expect.objectContaining({ pane: 'peek', path: '/c/s-unfiled', peeked: true }),
      }),
      's-alpha',
    )
    expect(usePeek.getState().peek?.href).toBe('/c/s-unfiled')
    expect(usePanes.getState().activeWorkspaceId).toBe('sp-alpha')

    // 2. Opening a task uniquely owned by Beta switches to Beta and opens it in a pane there.
    dispatch([
      {
        key: LAYOUT_REQUESTED_TOPIC,
        event: {
          type: 'LayoutCommandRequested',
          id: 'call-switch-task',
          session: 's-beta',
          op: { op: 'open_view', path: '/tasks/t-beta' },
        },
      } as never,
    ])
    expect(answer).toHaveBeenLastCalledWith(
      'call-switch-task',
      expect.objectContaining({
        kind: 'done',
        result: expect.objectContaining({
          pane: tileLeaf(tileId('view', '', '/tasks/t-beta')),
          path: '/tasks/t-beta',
          switched_space: 'sp-beta',
        }),
      }),
      's-beta',
    )
    expect(usePanes.getState().activeWorkspaceId).toBe('sp-beta')

    // 3. Harness-wide routes (e.g. /attention/<id>) from an out-of-Space session open directly in the active Space.
    dispatch([
      {
        key: LAYOUT_REQUESTED_TOPIC,
        event: {
          type: 'LayoutCommandRequested',
          id: 'call-harness-wide',
          session: 's-alpha',
          op: { op: 'open_view', path: '/attention/ask:1' },
        },
      } as never,
    ])
    expect(answer).toHaveBeenLastCalledWith(
      'call-harness-wide',
      expect.objectContaining({
        kind: 'done',
        result: expect.objectContaining({ path: '/attention/ask:1' }),
      }),
      's-alpha',
    )

    // 4. Non-open_view layout mutations (e.g. close) from an out-of-Space session still fail with not_in_active_space.
    dispatch([
      {
        key: LAYOUT_REQUESTED_TOPIC,
        event: {
          type: 'LayoutCommandRequested',
          id: 'call-close-other',
          session: 's-alpha',
          op: { op: 'close', pane: 's-alpha' },
        },
      } as never,
    ])
    expect(answer).toHaveBeenLastCalledWith(
      'call-close-other',
      { kind: 'failed', reason: 'not_in_active_space' },
      's-alpha',
    )
  } finally {
    off()
  }
})
