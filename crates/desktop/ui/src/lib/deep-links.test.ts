import '../components/settings/test-dom'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import { usePeek } from '@/lib/cross-space'
import {
  attentionDeepLink,
  deckDeepLink,
  formatDeepLink,
  isDeepLink,
  noteDeepLink,
  parseDeepLink,
  sessionDeepLink,
  taskDeepLink,
} from '@/lib/deep-links'
import { copyDeepLink, openDeepLink, openDeepLinkWithResult, registerDeepLinkNavigator } from '@/lib/open-deep-link'
import { DEFAULT_WORKSPACE_ID, DEFAULT_WORKSPACE_NAME, tileLeaf, usePanes, type WorkspaceRecord } from '@/lib/panes'
import { tiling, untile } from '@/lib/panes.testing'
import { queryKeys } from '@/lib/rpc'
import { tileId } from '@/lib/tiles'
import { active as activeScope } from '@/store/engine-scope'

const notifyMock = vi.hoisted(() =>
  Object.assign(vi.fn(), {
    info: vi.fn(),
    success: vi.fn(),
    error: vi.fn(),
    message: vi.fn(),
  }),
)
vi.mock('@/lib/notify', () => ({ notify: notifyMock }))

const setPhone = (on: boolean) => {
  window.matchMedia = () =>
    ({ matches: on, addEventListener() {}, removeEventListener() {} }) as unknown as MediaQueryList
}

function makeSpaces(): WorkspaceRecord[] {
  return [
    { id: DEFAULT_WORKSPACE_ID, name: DEFAULT_WORKSPACE_NAME, status: 'active', projects: null, layout: null },
    { id: 'sp-alpha', name: 'Alpha', status: 'active', projects: ['alpha'], layout: null },
    { id: 'sp-beta', name: 'Beta', status: 'active', projects: ['beta'], layout: null },
    { id: 'sp-shared', name: 'Shared', status: 'active', projects: ['shared'], layout: null },
    { id: 'sp-shared-2', name: 'Shared 2', status: 'active', projects: ['shared'], layout: null },
  ]
}

beforeEach(() => {
  setPhone(false)
  notifyMock.mockClear()
  notifyMock.info.mockClear()
  notifyMock.error.mockClear()
  usePeek.setState({ peek: null, previousSpaceId: null, previousSpaceName: null })
  usePanes.setState({
    workspaces: [{ id: DEFAULT_WORKSPACE_ID, name: DEFAULT_WORKSPACE_NAME, status: 'active', projects: null, layout: null }],
    activeWorkspaceId: DEFAULT_WORKSPACE_ID,
  })
  activeScope().qc.clear()
})

afterEach(() => {
  untile()
  usePeek.setState({ peek: null, previousSpaceId: null, previousSpaceName: null })
  activeScope().qc.clear()
})

describe('parseDeepLink (single canonical parser)', () => {
  test('parses theuth:// and app-relative deep links across every supported view family', () => {
    expect(parseDeepLink('theuth://tasks/01a27c87-9437-7405-b967-a26adacec86e')).toEqual({
      path: '/tasks/01a27c87-9437-7405-b967-a26adacec86e',
      theuthUrl: 'theuth://tasks/01a27c87-9437-7405-b967-a26adacec86e',
      crossSpace: { kind: 'task', id: '01a27c87-9437-7405-b967-a26adacec86e' },
    })
    expect(parseDeepLink('/tasks/01a27c87-9437-7405-b967-a26adacec86e')).toEqual({
      path: '/tasks/01a27c87-9437-7405-b967-a26adacec86e',
      theuthUrl: 'theuth://tasks/01a27c87-9437-7405-b967-a26adacec86e',
      crossSpace: { kind: 'task', id: '01a27c87-9437-7405-b967-a26adacec86e' },
    })
    expect(parseDeepLink('theuth://c/sess-1?cell=2')).toEqual({
      path: '/c/sess-1?cell=2',
      theuthUrl: 'theuth://c/sess-1?cell=2',
      crossSpace: { kind: 'session', id: 'sess-1' },
    })
    expect(parseDeepLink('theuth://sessions/sess-1#7')).toEqual({
      path: '/c/sess-1',
      theuthUrl: 'theuth://c/sess-1',
      crossSpace: { kind: 'session', id: 'sess-1' },
    })
    expect(parseDeepLink('/session/sess-1/')).toEqual({
      path: '/c/sess-1',
      theuthUrl: 'theuth://c/sess-1',
      crossSpace: { kind: 'session', id: 'sess-1' },
    })
    expect(parseDeepLink('theuth://decks/dk-1#sec-summary')).toEqual({
      path: '/decks/dk-1#sec-summary',
      theuthUrl: 'theuth://decks/dk-1#sec-summary',
      crossSpace: { kind: 'deck', id: 'dk-1' },
    })
    expect(parseDeepLink('/decks/dk-1#sec-summary')).toEqual({
      path: '/decks/dk-1#sec-summary',
      theuthUrl: 'theuth://decks/dk-1#sec-summary',
      crossSpace: { kind: 'deck', id: 'dk-1' },
    })
    expect(parseDeepLink('theuth://notes/n-42#blk-9')).toEqual({
      path: '/notes/n-42#blk-9',
      theuthUrl: 'theuth://notes/n-42#blk-9',
      crossSpace: { kind: 'note', id: 'n-42' },
    })
    expect(parseDeepLink('theuth://notes/n-42#blk-9?s=0a1b2c3d')).toEqual({
      path: '/notes/n-42#blk-9',
      theuthUrl: 'theuth://notes/n-42#blk-9',
      crossSpace: { kind: 'note', id: 'n-42' },
    })
    expect(parseDeepLink('theuth://attention/ask:abc:1')).toEqual({
      path: '/attention/ask:abc:1',
      theuthUrl: 'theuth://attention/ask:abc:1',
      crossSpace: null,
    })
    expect(parseDeepLink('/settings/appearance')).toEqual({
      path: '/settings/appearance',
      theuthUrl: 'theuth://settings/appearance',
      crossSpace: null,
    })
    expect(parseDeepLink('theuth://settings/environments/acme-prod')).toEqual({
      path: '/settings/environments/acme-prod',
      theuthUrl: 'theuth://settings/environments/acme-prod',
      crossSpace: null,
    })
    expect(parseDeepLink('theuth://meetings/m1@41:12')).toEqual({
      path: '/meetings/m1#t2472000',
      theuthUrl: 'theuth://meetings/m1#t2472000',
      crossSpace: { kind: 'meeting', id: 'm1' },
    })
    expect(parseDeepLink('theuth://items/TH-42')).toEqual({
      path: '/tasks?view=items&item=TH-42',
      theuthUrl: 'theuth://items/TH-42',
      crossSpace: { kind: 'task', id: 'TH-42' },
    })
    expect(parseDeepLink('theuth://items/01a27758-e599-70f1-a9d3-a2985edf273d?project=command-center')).toEqual({
      path: '/tasks?view=items&item=01a27758-e599-70f1-a9d3-a2985edf273d&project=command-center',
      theuthUrl: 'theuth://items/01a27758-e599-70f1-a9d3-a2985edf273d?project=command-center',
      crossSpace: { kind: 'task', id: '01a27758-e599-70f1-a9d3-a2985edf273d' },
    })
    expect(parseDeepLink('/items/01a27758-e599-70f1-a9d3-a2985edf273d')).toEqual({
      path: '/tasks?view=items&item=01a27758-e599-70f1-a9d3-a2985edf273d',
      theuthUrl: 'theuth://items/01a27758-e599-70f1-a9d3-a2985edf273d',
      crossSpace: { kind: 'task', id: '01a27758-e599-70f1-a9d3-a2985edf273d' },
    })
    expect(
      parseDeepLink('theuth://tasks?project=Theuth&state=doing&state=blocked&owner=frontend&include-done=true'),
    ).toEqual({
      path: '/tasks?project=Theuth&state=doing&state=blocked&owner=frontend&include-done=true',
      theuthUrl: 'theuth://tasks?project=Theuth&state=doing&state=blocked&owner=frontend&include-done=true',
      crossSpace: null,
    })
    expect(parseDeepLink('theuth://terminals/01JTERM#cmd-3')).toEqual({
      path: '/terminals/01JTERM#cmd-3',
      theuthUrl: 'theuth://terminals/01JTERM#cmd-3',
      crossSpace: { kind: 'terminal', id: '01JTERM' },
    })
    expect(parseDeepLink('theuth://knowledge/ops/dr')).toEqual({
      path: '/knowledge/ops/dr',
      theuthUrl: 'theuth://knowledge/ops/dr',
      crossSpace: { kind: 'knowledge', id: 'ops/dr' },
    })
    expect(parseDeepLink('THEUTH://tasks/t-1')).toEqual({
      path: '/tasks/t-1',
      theuthUrl: 'theuth://tasks/t-1',
      crossSpace: { kind: 'task', id: 't-1' },
    })
  })

  test('rejects external schemes, quit, traversal, protocol-relative, and unknown routes', () => {
    for (const bad of [
      '',
      '   ',
      null,
      undefined,
      42,
      'https://example.com/tasks/1',
      'http://example.com',
      'javascript:alert(1)',
      'data:text/html,hi',
      'ftp://example.com',
      'theuth://',
      'theuth:///tasks/1',
      'theuth://quit',
      'theuth://quit/now',
      '//evil.example/tasks/1',
      '/tasks/../secrets',
      'theuth://tasks/../secrets',
      '/does-not-exist',
      'theuth://does-not-exist/1',
      '/tasks/a/b/c',
      '/c',
      '/c/',
      '/tasks/id with space',
      '/tasks/id\nfoo',
      `/${'a'.repeat(520)}`,
    ]) {
      expect(parseDeepLink(bad)).toBeNull()
      expect(isDeepLink(bad)).toBe(false)
    }
  })

  test('canonical copy-link formatters round-trip cleanly through parseDeepLink', () => {
    const taskUrl = taskDeepLink('01a27c87-9437-7405-b967-a26adacec86e')
    expect(taskUrl).toBe('theuth://tasks/01a27c87-9437-7405-b967-a26adacec86e')
    expect(parseDeepLink(taskUrl)?.path).toBe('/tasks/01a27c87-9437-7405-b967-a26adacec86e')

    const noteUrl = noteDeepLink('n-1', 'blk-7')
    expect(noteUrl).toBe('theuth://notes/n-1#blk-7')
    expect(parseDeepLink(noteUrl)?.path).toBe('/notes/n-1#blk-7')
    expect(noteDeepLink('n-1')).toBe('theuth://notes/n-1')

    const deckSecUrl = deckDeepLink('dk-1', 'sec-ops')
    expect(deckSecUrl).toBe('theuth://decks/dk-1#sec-ops')
    expect(parseDeepLink(deckSecUrl)?.path).toBe('/decks/dk-1#sec-ops')
    expect(deckDeepLink('dk-1')).toBe('theuth://decks/dk-1')

    const attUrl = attentionDeepLink('ask:abc:1')
    expect(attUrl).toBe('theuth://attention/ask:abc:1')
    expect(parseDeepLink(attUrl)?.path).toBe('/attention/ask:abc:1')

    const sessUrl = sessionDeepLink('s-42')
    expect(sessUrl).toBe('theuth://c/s-42')
    expect(parseDeepLink(sessUrl)?.path).toBe('/c/s-42')

    expect(formatDeepLink('/decks/dk-1#sec-1')).toBe('theuth://decks/dk-1#sec-1')
    expect(formatDeepLink('/unknown')).toBeNull()
  })

  test('249 §9.3: parses front-page deck sub-paths (editions, stories[@n], items) in both schemes', () => {
    const deckId = 'fp7cq2mz9x4kd1rw8tbn3e6hya'
    expect(parseDeepLink(`theuth://decks/${deckId}/editions/41`)).toEqual({
      path: `/decks/${deckId}/editions/41`,
      theuthUrl: `theuth://decks/${deckId}/editions/41`,
      crossSpace: { kind: 'deck', id: deckId },
      anchor: { type: 'edition', id: '41', edition: 41 },
    })
    expect(parseDeepLink(`theuth://decks/${deckId}/stories/st-8e41c0a2d7@41`)).toEqual({
      path: `/decks/${deckId}/stories/st-8e41c0a2d7@41`,
      theuthUrl: `theuth://decks/${deckId}/stories/st-8e41c0a2d7@41`,
      crossSpace: { kind: 'deck', id: deckId },
      anchor: { type: 'story', id: 'st-8e41c0a2d7', edition: 41 },
    })
    expect(parseDeepLink(`/decks/${deckId}/stories/st-8e41c0a2d7`)).toEqual({
      path: `/decks/${deckId}/stories/st-8e41c0a2d7`,
      theuthUrl: `theuth://decks/${deckId}/stories/st-8e41c0a2d7`,
      crossSpace: { kind: 'deck', id: deckId },
      anchor: { type: 'story', id: 'st-8e41c0a2d7', edition: null },
    })
    expect(parseDeepLink(`theuth://decks/${deckId}/items/it-5f0b9e13c2a47d68`)).toEqual({
      path: `/decks/${deckId}/items/it-5f0b9e13c2a47d68`,
      theuthUrl: `theuth://decks/${deckId}/items/it-5f0b9e13c2a47d68`,
      crossSpace: { kind: 'deck', id: deckId },
      anchor: { type: 'item', id: 'it-5f0b9e13c2a47d68', edition: null },
    })
    expect(parseDeepLink(`theuth://decks/${deckId}/editions/notanumber`)).toBeNull()
    expect(parseDeepLink(`theuth://decks/${deckId}/stories/bad-prefix`)).toBeNull()
    expect(parseDeepLink(`theuth://decks/${deckId}/items/bad-prefix`)).toBeNull()
  })
})

describe('openDeepLink (pane placement, cross-Space switch/peek, mobile)', () => {
  test('opens /tasks/<id>, /c/<session>, and theuth://decks/<id>#<section> in a pane beside the current one', () => {
    tiling(['chat-1'])
    usePanes.setState({ focused: 'chat-1' })

    const r1 = openDeepLinkWithResult('/tasks/t-1')
    expect(r1.opened).toBe(true)
    const taskLeaf = tileLeaf(tileId('view', '', '/tasks/t-1'))
    expect(usePanes.getState().leaves).toEqual(['chat-1', taskLeaf])

    const r2 = openDeepLinkWithResult('theuth://c/chat-2')
    expect(r2.opened).toBe(true)
    expect(usePanes.getState().leaves).toContain('chat-2')

    const r3 = openDeepLinkWithResult('theuth://decks/dk-1#sec-2')
    expect(r3.opened).toBe(true)
    const deckLeaf = tileLeaf(tileId('view', '', '/decks/dk-1#sec-2'))
    expect(usePanes.getState().leaves).toContain(deckLeaf)
  })

  test('switches Space when target belongs to a sole other active Space', () => {
    tiling(['chat-alpha'])
    usePanes.setState({ workspaces: makeSpaces(), activeWorkspaceId: 'sp-alpha', focused: 'chat-alpha' })
    activeScope().qc.setQueryData(['tasks'], [{ id: 't-beta', project: 'beta' }])

    const res = openDeepLinkWithResult('theuth://tasks/t-beta')
    expect(res.opened).toBe(true)
    expect(res.decision?.action).toBe('switch')
    expect(usePanes.getState().activeWorkspaceId).toBe('sp-beta')
    expect(usePeek.getState().previousSpaceId).toBe('sp-alpha')
    expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('view', '', '/tasks/t-beta')))
  })

  test('switches Space for theuth://items/<id> using cached items project', () => {
    tiling(['chat-alpha'])
    usePanes.setState({ workspaces: makeSpaces(), activeWorkspaceId: 'sp-alpha', focused: 'chat-alpha' })
    activeScope().qc.setQueryData(['items', 'list', { include_closed: true, project: null }], [
      { id: 'item-beta-1', key: 'B-1', project: 'beta' },
    ])

    const res = openDeepLinkWithResult('theuth://items/item-beta-1')
    expect(res.opened).toBe(true)
    expect(res.decision?.action).toBe('switch')
    expect(usePanes.getState().activeWorkspaceId).toBe('sp-beta')
    expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('view', '', '/tasks?view=items&item=item-beta-1')))
  })

  test('opens Peek overlay (leaving active Space layout untouched) when target is Unfiled or in multiple Spaces', () => {
    tiling(['chat-alpha'])
    usePanes.setState({ workspaces: makeSpaces(), activeWorkspaceId: 'sp-alpha', focused: 'chat-alpha' })
    activeScope().qc.setQueryData(queryKeys.sessions, [
      { id: 'chat-alpha', parent: null, project: 'alpha' },
      { id: 'chat-shared', parent: null, project: 'shared' },
    ])

    const res = openDeepLinkWithResult('/c/chat-shared')
    expect(res.opened).toBe(true)
    expect(res.decision?.action).toBe('peek')
    expect(usePanes.getState().activeWorkspaceId).toBe('sp-alpha')
    expect(usePanes.getState().leaves).toEqual(['chat-alpha'])
    expect(usePeek.getState().peek).toMatchObject({
      href: '/c/chat-shared',
      target: { kind: 'session', id: 'chat-shared', project: 'shared' },
    })
  })

  test('harness-wide routes (/attention/<id>, /settings/<tab>) open directly in active custom Space without switching', () => {
    tiling(['chat-alpha'])
    usePanes.setState({ workspaces: makeSpaces(), activeWorkspaceId: 'sp-alpha', focused: 'chat-alpha' })

    expect(openDeepLink('theuth://attention/ask:abc:1')).toBe(true)
    expect(usePanes.getState().activeWorkspaceId).toBe('sp-alpha')
    expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('view', '', '/attention/ask:abc:1')))

    expect(openDeepLink('/settings/appearance')).toBe(true)
    expect(usePanes.getState().leaves).toContain(tileLeaf(tileId('view', '', '/settings/appearance')))
  })

  test('navigates directly on mobile layout (iOS / narrow viewport)', () => {
    setPhone(true)
    const nav = vi.fn()
    const off = registerDeepLinkNavigator(nav)
    try {
      expect(openDeepLink('theuth://tasks/t-mobile')).toBe(true)
      expect(nav).toHaveBeenCalledWith('/tasks/t-mobile')
    } finally {
      off()
    }
  })

  test('copyDeepLink writes to clipboard and confirms via toast', async () => {
    const writeText = vi.fn(async () => {})
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true })

    await expect(copyDeepLink(taskDeepLink('t-99'), 'task link')).resolves.toBe(true)
    expect(writeText).toHaveBeenCalledWith('theuth://tasks/t-99')
    expect(notifyMock).toHaveBeenCalledWith('Copied task link')
  })
})
