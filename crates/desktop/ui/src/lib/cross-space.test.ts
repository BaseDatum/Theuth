import { beforeEach, describe, expect, it, vi } from 'vitest'
import { mergeActiveProjectNames } from '@/components/chat/ProjectPicker'
import {
  EMPTY_FILTER,
  matchesFilter,
  pruneFilter,
  spaceCounts,
  spacesForItem,
} from '@/components/attention/model'
import { filterSessionsByLens, runningOutsideLens } from '@/components/sidebar/SessionList'
import { parseTheuthHref } from '@/lib/citations'
import {
  backToPreviousSpace,
  clearPendingTileArrivals,
  decideCrossSpaceOpen,
  flushPendingTileArrivals,
  isSessionInActiveSpace,
  notifyBackgroundLiveBrowser,
  openAcrossLenses,
  pendingTileArrivalCount,
  queuePendingTileArrival,
  resolveDefaultProject,
  resolveSessionRootProject,
  switchFromPeek,
  usePeek,
} from '@/lib/cross-space'
import { type Lens, MAIN_ID, MAIN_LENS, rememberProject } from '@/lib/lens'
import { isInferredMeetingProject } from '@/lib/meeting-project'
import { usePanes } from '@/lib/panes'
import {
  callScopedSearch,
  createSearchState,
  scopedSearchQueryKey,
  searchScopeForLens,
} from '@/lib/search'
import { openDraftSession, useDrafts } from '@/lib/drafts'
import { useNotices } from '@/store/notices'
import { active as activeScope } from '@/store/engine-scope'
import { queryKeys } from '@/lib/rpc'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'

const ALPHA: Lens = { id: 'ws-alpha', name: 'Alpha', status: 'active', projects: ['Client A', 'Shared'] }
const BETA: Lens = { id: 'ws-beta', name: 'Beta', status: 'active', projects: ['Client B', 'Shared'] }
const GAMMA: Lens = { id: 'ws-gamma', name: 'Gamma', status: 'active', projects: ['Client C'] }
const ARCHIVED_SPACE: Lens = { id: 'ws-old', name: 'Old', status: 'archived', projects: ['Legacy'] }
const SPACES: Lens[] = [MAIN_LENS, ALPHA, BETA, GAMMA, ARCHIVED_SPACE]

function makeSession(overrides: Partial<SessionSummary> & { id: string }): SessionSummary {
  return {
    title: overrides.id,
    name: null,
    parent: null,
    project: null,
    desk: null,
    archived: false,
    updated_at: '2026-12-03T12:00:00Z',
    created_at: '2026-12-03T12:00:00Z',
    ...overrides,
  } as SessionSummary
}

function makeAttention(overrides: Partial<AttentionItem> & { id: string }): AttentionItem {
  return {
    kind: 'approval',
    title: overrides.id,
    at_ms: 1000,
    project: null,
    ...overrides,
  } as AttentionItem
}

const EMPTY_LAYOUT = { schema: 1 as const, root: null, floating: [], hidden: [], views: {} }

function resetStores() {
  usePeek.setState({ peek: null, previousSpaceId: null, previousSpaceName: null, previousHref: null })
  useNotices.getState().clear()
  clearPendingTileArrivals()
  usePanes.setState({
    activeWorkspaceId: MAIN_ID,
    workspaces: [
      { id: MAIN_ID, name: 'Main', status: 'active', layout: { ...EMPTY_LAYOUT } },
      { id: ALPHA.id, name: ALPHA.name, status: 'active', projects: ALPHA.projects ?? [], layout: { ...EMPTY_LAYOUT } },
      { id: BETA.id, name: BETA.name, status: 'active', projects: BETA.projects ?? [], layout: { ...EMPTY_LAYOUT } },
      { id: ARCHIVED_SPACE.id, name: ARCHIVED_SPACE.name, status: 'archived', projects: ARCHIVED_SPACE.projects ?? [], layout: { ...EMPTY_LAYOUT } },
    ],
    leaves: ['s-active-alpha'],
    focused: 's-active-alpha',
  })
}

describe('233 W4b: cross-Space opens & Peek', () => {
  beforeEach(resetStores)

  it('decision table: Main, in-Space, and knowledge open normally', () => {
    expect(decideCrossSpaceOpen(SPACES, MAIN_ID, { kind: 'note', project: null })).toEqual({ action: 'open' })
    expect(decideCrossSpaceOpen(SPACES, ALPHA.id, { kind: 'note', project: 'Client A' })).toEqual({ action: 'open' })
    expect(decideCrossSpaceOpen(SPACES, ALPHA.id, { kind: 'knowledge', project: null })).toEqual({ action: 'open' })
  })

  it('decision table: sole active Space triggers switch; multi, none, unfiled, or archived-only triggers peek', () => {
    const sw = decideCrossSpaceOpen(SPACES, ALPHA.id, { kind: 'note', project: 'Client B' })
    expect(sw.action).toBe('switch')
    if (sw.action === 'switch') {
      expect(sw.space.id).toBe(BETA.id)
      expect(sw.previous.id).toBe(ALPHA.id)
    }

    const multi = decideCrossSpaceOpen(SPACES, GAMMA.id, { kind: 'note', project: 'Shared' })
    expect(multi.action).toBe('peek')
    if (multi.action === 'peek') {
      expect(multi.matchingSpaces.map((s) => s.id)).toEqual([ALPHA.id, BETA.id])
    }

    const unfiled = decideCrossSpaceOpen(SPACES, ALPHA.id, { kind: 'note', project: null })
    expect(unfiled.action).toBe('peek')
    if (unfiled.action === 'peek') {
      expect(unfiled.matchingSpaces).toEqual([])
    }

    const archivedOnly = decideCrossSpaceOpen(SPACES, ALPHA.id, { kind: 'note', project: 'Legacy' })
    expect(archivedOnly.action).toBe('peek')
    if (archivedOnly.action === 'peek') {
      expect(archivedOnly.matchingSpaces).toEqual([])
    }
  })

  it('openAcrossLenses switches on sole Space, posts status-bar notice with Back, and backToPreviousSpace returns', () => {
    usePanes.setState({ activeWorkspaceId: ALPHA.id })
    const opened: string[] = []
    const decision = openAcrossLenses(
      { kind: 'note', id: 'n1', project: 'Client B', open: () => opened.push('n1') },
    )
    expect(decision.action).toBe('switch')
    expect(usePanes.getState().activeWorkspaceId).toBe(BETA.id)
    expect(opened).toEqual(['n1'])

    const notice = useNotices.getState().current
    expect(notice?.text).toContain('Switched to Beta')
    expect(notice?.text).toContain('Back to Alpha')
    expect(notice?.action?.label).toBe('← Back to Alpha')

    expect(backToPreviousSpace()).toBe(true)
    expect(usePanes.getState().activeWorkspaceId).toBe(ALPHA.id)
  })

  it('openAcrossLenses opens Peek for Unfiled / multi-Space targets without mutating current Space layout', () => {
    usePanes.setState({ activeWorkspaceId: ALPHA.id, leaves: ['s-alpha-1'], focused: 's-alpha-1' })
    const layoutBefore = usePanes.getState().workspaces.find((w) => w.id === ALPHA.id)?.layout
    const openSpy = vi.fn()
    const navSpy = vi.fn()

    const decision = openAcrossLenses(
      { kind: 'note', id: 'n-unfiled', project: null, title: 'Loose note', open: openSpy },
      { navigate: navSpy },
    )
    expect(decision.action).toBe('peek')
    expect(openSpy).not.toHaveBeenCalled()
    expect(navSpy).not.toHaveBeenCalled()
    expect(usePanes.getState().activeWorkspaceId).toBe(ALPHA.id)
    expect(usePanes.getState().leaves).toEqual(['s-alpha-1'])
    expect(usePanes.getState().workspaces.find((w) => w.id === ALPHA.id)?.layout).toBe(layoutBefore)
    expect(usePeek.getState().peek?.target.id).toBe('n-unfiled')

    // Closing Peek leaves Space & layout untouched
    usePeek.getState().closePeek()
    expect(usePeek.getState().peek).toBeNull()
    expect(usePanes.getState().activeWorkspaceId).toBe(ALPHA.id)
    expect(usePanes.getState().leaves).toEqual(['s-alpha-1'])

    // Switching from Peek moves to target Space and opens it
    openAcrossLenses({ kind: 'note', id: 'n-unfiled', project: null, open: openSpy }, { navigate: navSpy })
    expect(switchFromPeek(MAIN_ID, navSpy)).toBe(true)
    expect(usePanes.getState().activeWorkspaceId).toBe(MAIN_ID)
    expect(openSpy).toHaveBeenCalledTimes(1)
  })

  it('resolveSessionRootProject walks parent links for subagents', () => {
    const sessions = [
      makeSession({ id: 'root', project: 'Client A', parent: null }),
      makeSession({ id: 'child', project: null, parent: 'root' }),
      makeSession({ id: 'grandchild', project: null, parent: 'child' }),
      makeSession({ id: 'unfiled', project: null, parent: null }),
    ]
    expect(resolveSessionRootProject('grandchild', sessions)).toBe('Client A')
    expect(resolveSessionRootProject('unfiled', sessions)).toBeNull()
    expect(resolveSessionRootProject('missing', sessions)).toBeUndefined()
  })

  it('isSessionInActiveSpace gates agent layout ops and pending tile arrivals queue + flush', () => {
    expect(isSessionInActiveSpace('s-b', { spaces: SPACES, activeId: ALPHA.id, leaves: ['s-a'], project: 'Client B' })).toBe(false)
    expect(isSessionInActiveSpace('s-a', { spaces: SPACES, activeId: ALPHA.id, leaves: ['s-a'], project: 'Client A' })).toBe(true)
    expect(isSessionInActiveSpace('s-b', { spaces: SPACES, activeId: MAIN_ID, leaves: [], project: 'Client B' })).toBe(true)

    const replay = vi.fn()
    queuePendingTileArrival('s-hidden', 'note:n1', replay, { title: 'Spec', notifyUser: false })
    expect(pendingTileArrivalCount('s-hidden')).toBe(1)
    expect(flushPendingTileArrivals('s-hidden')).toBe(1)
    expect(replay).toHaveBeenCalledTimes(1)
    expect(pendingTileArrivalCount('s-hidden')).toBe(0)
  })

  it('parseTheuthHref supports whiteboards, decks, and notebooks', () => {
    expect(parseTheuthHref('theuth://whiteboards/wb-1')).toMatchObject({ kind: 'whiteboards', id: 'wb-1' })
    expect(parseTheuthHref('theuth://decks/dk-1')).toMatchObject({ kind: 'decks', id: 'dk-1' })
    expect(parseTheuthHref('theuth://notebooks/nb-1')).toMatchObject({ kind: 'notebooks', id: 'nb-1' })
  })
})

describe('233 W4b: Scoped lists & Unfiled only in Main', () => {
  it('filterSessionsByLens keeps Unfiled only in Main, resolves subagent root project, and hides system sessions', () => {
    const sessions = [
      makeSession({ id: 'a1', project: 'Client A' }),
      makeSession({ id: 'a1-sub', parent: 'a1', project: null }),
      makeSession({ id: 'b1', project: 'Client B' }),
      makeSession({ id: 'u1', project: null }),
      makeSession({ id: 'sys-plugin', project: 'Client A', kind: 'system' }),
    ]
    expect(filterSessionsByLens(sessions, MAIN_LENS).map((s) => s.id)).toEqual(['a1', 'a1-sub', 'b1', 'u1'])
    expect(filterSessionsByLens(sessions, ALPHA).map((s) => s.id)).toEqual(['a1', 'a1-sub'])
    expect(filterSessionsByLens(sessions, BETA).map((s) => s.id)).toEqual(['b1'])
  })

  it('runningOutsideLens reports running roots outside active Space only', () => {
    const roots = [
      makeSession({ id: 'a1', project: 'Client A' }),
      makeSession({ id: 'b1', project: 'Client B' }),
      makeSession({ id: 'u1', project: null }),
    ]
    const activeSet = new Set(['a1', 'b1', 'u1'])
    expect(runningOutsideLens(roots, activeSet, MAIN_LENS)).toEqual([])
    expect(runningOutsideLens(roots, activeSet, ALPHA).map((s) => s.id)).toEqual(['b1', 'u1'])
  })
})

describe('233 W4b: Search scope, RPC params & Space-keyed caches', () => {
  it('searchScopeForLens & scopedSearchQueryKey isolate caches per Space and Everywhere toggle', () => {
    const mainScope = searchScopeForLens(MAIN_LENS, false)
    const alphaScope = searchScopeForLens(ALPHA, false)
    const alphaEverywhere = searchScopeForLens(ALPHA, true)
    const betaScope = searchScopeForLens(BETA, false)

    expect(mainScope.scoped).toBe(false)
    expect(mainScope.params).toEqual({ projects: null, include_unfiled: true })

    expect(alphaScope.scoped).toBe(true)
    expect(alphaScope.params).toEqual({ projects: ['Client A', 'Shared'], include_unfiled: false })

    expect(alphaEverywhere.scoped).toBe(false)
    expect(alphaEverywhere.params).toEqual({ projects: null, include_unfiled: true })

    const kAlpha = scopedSearchQueryKey('plan', ['notes'], 10, 0, alphaScope.scopeKey)
    const kBeta = scopedSearchQueryKey('plan', ['notes'], 10, 0, betaScope.scopeKey)
    const kEvery = scopedSearchQueryKey('plan', ['notes'], 10, 0, alphaEverywhere.scopeKey)
    expect(kAlpha[0]).toBe('search')
    expect(kAlpha).not.toEqual(kBeta)
    expect(kAlpha).not.toEqual(kEvery)
  })

  it('callScopedSearch omits scope arg when unscoped and passes SearchScope object when scoped', async () => {
    const search = vi.fn(async () => ({ groups: [] }))
    const api = { search } as unknown as Parameters<typeof callScopedSearch>[0]

    await callScopedSearch(api, 'q', ['notes'], 10, searchScopeForLens(MAIN_LENS, false).params)
    expect(search).toHaveBeenLastCalledWith('q', ['notes'], 10)

    await callScopedSearch(api, 'q', ['notes'], 10, searchScopeForLens(ALPHA, false).params)
    expect(search).toHaveBeenLastCalledWith('q', ['notes'], 10, {
      projects: ['Client A', 'Shared'],
      include_unfiled: false,
    })
  })

  it('search store tracks groupsScope and clears stored groups when toggling Everywhere', () => {
    const store = createSearchState()
    store.getState().setGroups([], 123, 'plan', ['notes'], 'ws-alpha:space:Client A')
    expect(store.getState().groupsScope).toBe('ws-alpha:space:Client A')
    store.getState().setEverywhere(true)
    expect(store.getState().everywhere).toBe(true)
    expect(store.getState().groupsScope).toBe('')
    expect(store.getState().groups).toEqual([])
  })
})

describe('233 W4b: New-item default resolution & per-Space drafts', () => {
  beforeEach(resetStores)

  it('resolveDefaultProject enforces hostProject > lastProject > first active project > null (Main = null)', () => {
    expect(resolveDefaultProject(MAIN_LENS, { lastProject: 'Client A' })).toBeNull()
    expect(resolveDefaultProject(MAIN_LENS, { hostProject: 'Client A' })).toBe('Client A')
    expect(resolveDefaultProject(ALPHA, { hostProject: 'Client B', lastProject: 'Client A' })).toBe('Client B')
    expect(resolveDefaultProject(ALPHA, { lastProject: 'Shared' })).toBe('Shared')
    expect(resolveDefaultProject(ALPHA, { lastProject: 'NotInAlpha' })).toBe('Client A')
    expect(
      resolveDefaultProject(ALPHA, {
        lastProject: 'Client A',
        archivedProjects: new Set(['Client A']),
      }),
    ).toBe('Shared')
    expect(
      resolveDefaultProject(ALPHA, {
        hostProject: 'Client A',
        archivedProjects: new Set(['Client A']),
      }),
    ).toBe('Shared')
  })

  it('useDrafts isolates create-settings per Space, clears opening on Space switch, and openDraftSession passes Space project', async () => {
    useDrafts.getState().spend()
    usePanes.setState({ activeWorkspaceId: ALPHA.id })
    useDrafts.getState().setCreate({ project: 'Shared' })
    useDrafts.getState().setOpening({
      open: { session: 'held-alpha', retention: 'durable' } as never,
      engine: null,
      cwd: null,
    })

    // Switching to Beta clears `opening` and swaps to Beta's own empty settings
    usePanes.setState({ activeWorkspaceId: BETA.id })
    expect(useDrafts.getState().opening).toBeNull()
    expect(useDrafts.getState().settings.create).toBeUndefined()

    // In Beta with no explicit create.project, openDraftSession resolves Beta's default project ('Client B')
    rememberProject(BETA.id, 'Client B')
    const create_session = vi.fn(async (opts: Record<string, unknown>) => ({ session: 'new-beta', retention: 'durable', opts }))
    const new_session = vi.fn(async () => 'plain-session')
    const api = { create_session, new_session } as unknown as Parameters<typeof openDraftSession>[0]
    const res = await openDraftSession(api)
    expect(res.id).toBe('new-beta')
    expect(create_session).toHaveBeenCalledTimes(1)
    expect(create_session.mock.calls[0]?.[0]).toMatchObject({ project: 'Client B' })
    expect(new_session).not.toHaveBeenCalled()

    // Switching back to Alpha restores Alpha's per-Space create-settings
    usePanes.setState({ activeWorkspaceId: ALPHA.id })
    expect(useDrafts.getState().settings.create?.project).toBe('Shared')
  })
})

describe('233 W4b: Archived projects, Inbox Space filter & Meeting inferred chip', () => {
  it('mergeActiveProjectNames never resurrects archived projects carried by old sessions/tasks', () => {
    const names = mergeActiveProjectNames(
      [
        { name: 'Active One', status: 'active' },
        { name: 'Old Archived', status: 'archived' },
      ],
      ['Old Archived', 'Implicit Label', null, '  '],
    )
    expect(names).toEqual(['Active One', 'Implicit Label'])
  })

  it('Attention Space badges, filtering, and sticky empty Space filter in pruneFilter', () => {
    const itemA = makeAttention({ id: 'i1', project: 'Client A' })
    const itemShared = makeAttention({ id: 'i2', project: 'Shared' })
    const itemUnfiled = makeAttention({ id: 'i3', project: null })

    expect(spacesForItem(itemA, SPACES).map((s) => s.name)).toEqual(['Alpha'])
    expect(spacesForItem(itemShared, SPACES).map((s) => s.name)).toEqual(['Alpha', 'Beta'])
    expect(spacesForItem(itemUnfiled, SPACES)).toEqual([])

    expect(spaceCounts([itemA, itemUnfiled], SPACES)).toEqual([
      { id: ALPHA.id, name: 'Alpha', n: 1 },
      { id: BETA.id, name: 'Beta', n: 0 },
      { id: GAMMA.id, name: 'Gamma', n: 0 },
    ])

    const betaFilter = { ...EMPTY_FILTER, space: { type: 'space' as const, id: BETA.id } }
    expect(matchesFilter(itemA, betaFilter, SPACES)).toBe(false)
    expect(matchesFilter(itemShared, betaFilter, SPACES)).toBe(true)

    // Sticky when empty (0 items match Beta), as long as Beta still exists in validSpaceIds
    expect(pruneFilter(betaFilter, [], [], [MAIN_ID, ALPHA.id, BETA.id])).toBe(betaFilter)
    // Only reset if the Space itself was deleted
    expect(pruneFilter(betaFilter, [], [], [MAIN_ID, ALPHA.id]).space).toEqual({ type: 'all' })
  })

  it('isInferredMeetingProject identifies inferred transcript filings only', () => {
    expect(isInferredMeetingProject({ project: 'Client A', project_source: 'inferred' })).toBe(true)
    expect(isInferredMeetingProject({ project: 'Client A', project_source: 'manual' })).toBe(false)
    expect(isInferredMeetingProject({ project: 'Client A', project_source: null })).toBe(false)
    expect(isInferredMeetingProject({ project: null, project_source: 'inferred' })).toBe(false)
  })

  it('notifyBackgroundLiveBrowser posts status-bar notice without switching Space or opening Peek (m12a)', () => {
    resetStores()
    usePanes.setState({ activeWorkspaceId: BETA.id })
    activeScope().qc.setQueryData(queryKeys.sessions, [
      { id: 's-alpha', parent: null, project: 'Client A' },
      { id: 's-unfiled', parent: null, project: null },
    ])

    notifyBackgroundLiveBrowser('s-alpha')
    expect(usePanes.getState().activeWorkspaceId).toBe(BETA.id)
    expect(usePeek.getState().peek).toBeNull()
    expect(useNotices.getState().current?.text).toBe('Live browser in Alpha · open it from there')

    notifyBackgroundLiveBrowser('s-unfiled')
    expect(usePanes.getState().activeWorkspaceId).toBe(BETA.id)
    expect(usePeek.getState().peek).toBeNull()
    expect(useNotices.getState().current?.text).toBe('Live browser in Main · open it from there')
  })
})
