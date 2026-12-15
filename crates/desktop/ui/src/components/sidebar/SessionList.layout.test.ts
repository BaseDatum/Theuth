import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import type * as Popout from '@/lib/popout'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider } from '@/components/ui/sidebar'
import { usePanes } from '@/lib/panes'
import { queryKeys } from '@/lib/rpc'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import { empty } from '@/store/reduce'
import { useSessions } from '@/store/sessions'
import type { AgentInfo } from '@/store/ui-events'
import { SessionList } from './SessionList'

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof import('@tanstack/react-router')>()),
  useNavigate: () => vi.fn(),
  Link: ({ to, params = {}, ...props }: ComponentProps<'a'> & { to: string; params?: Record<string, string> }) =>
    createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: (methods: string[]) => methods.includes('list_sessions') }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: () => false, openPopout: vi.fn(async () => {}) }))

const summary = (id: string, updated_at: string, opts: Partial<SessionSummary> = {}): SessionSummary =>
  receiveComponent('method.agent.output.SessionSummary', {
    id,
    created_at: updated_at,
    updated_at,
    title: id,
    tags: [],
    model: 'm',
    parent: null,
    name: null,
    effort: null,
    agent: null,
    cwd: null,
    pinned: false,
    archived: false,
    project: null,
    notebook: null,
    retention: 'durable',
    running: true,
    owner: '',
    epoch: 1,
    memory: 'epochs',
    here: true,
    ...opts,
  })

const agent = (parent: string, id: string, started_at: string): AgentInfo =>
  receiveComponent('method.agent.output.AgentInfo', {
    id,
    parent,
    depth: 1,
    name: id,
    agent: null,
    model: 'gemini-5.5',
    state: { state: 'running' },
    started_at,
    finished_at: null,
    last: '',
  })

/** Realistic CSS layout height for each virtualized `<li>` in jsdom (which has no layout engine). */
function naturalHeight(li: HTMLElement): number {
  const tree = li.querySelector<HTMLElement>('.flex-col')
  if (tree) {
    // SubagentRow (`h-7` = 28px) + optional `Show more`/`Show less` button (`h-7` = 28px) + `mb-1` (4px).
    const rows = tree.querySelectorAll('a[href^="/c/"], button').length
    return rows > 0 ? rows * 28 + 4 : 0
  }
  if (li.querySelector('a[href^="/c/"]')) return 36 // SessionItem (`h-9`)
  if (li.textContent?.trim()) return 38 // section label (`Active`, etc.)
  return 0 // empty AgentTree (`return null`)
}

type ObserverEntry = { cb: ResizeObserverCallback; targets: Set<Element> }
const observers = new Set<ObserverEntry>()
const OriginalRO = globalThis.ResizeObserver

class ControlledResizeObserver {
  private entry: ObserverEntry
  constructor(cb: ResizeObserverCallback) {
    this.entry = { cb, targets: new Set() }
    observers.add(this.entry)
  }
  observe(el: Element) {
    this.entry.targets.add(el)
    if (el.tagName === 'LI') {
      Object.defineProperty(el, 'offsetHeight', { configurable: true, get: () => naturalHeight(el as HTMLElement) })
    }
  }
  unobserve(el: Element) {
    this.entry.targets.delete(el)
  }
  disconnect() {
    this.entry.targets.clear()
    observers.delete(this.entry)
  }
}

function flushResize() {
  for (const obs of [...observers]) {
    const entries: ResizeObserverEntry[] = []
    for (const target of obs.targets) {
      if (!target.isConnected) continue
      const h = target.tagName === 'LI' ? naturalHeight(target as HTMLElement) : 800
      entries.push({
        target,
        contentRect: { width: 260, height: h } as DOMRectReadOnly,
        borderBoxSize: [{ inlineSize: 260, blockSize: h }] as unknown as ReadonlyArray<ResizeObserverSize>,
        contentBoxSize: [{ inlineSize: 260, blockSize: h }] as unknown as ReadonlyArray<ResizeObserverSize>,
        devicePixelContentBoxSize: [] as unknown as ReadonlyArray<ResizeObserverSize>,
      })
    }
    if (entries.length) obs.cb(entries, {} as ResizeObserver)
  }
}

let listSessionsData: SessionSummary[] = []
let agentsBySession: Record<string, AgentInfo[]> = {}
const api = {
  list_sessions: async () => listSessionsData,
  list_agents: async (session: string) => agentsBySession[session] ?? [],
}

let unmount = async () => {}
let client: QueryClient

async function mount(active = 's1') {
  const scrollEl = document.body.appendChild(document.createElement('div'))
  Object.defineProperty(scrollEl, 'clientHeight', { configurable: true, value: 800 })
  Object.defineProperty(scrollEl, 'offsetHeight', { configurable: true, value: 800 })
  scrollEl.getBoundingClientRect = () => ({ top: 0, left: 0, right: 260, bottom: 800, width: 260, height: 800, x: 0, y: 0, toJSON() {} })
  const root = createRoot(scrollEl)
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root.render(
      createElement(
        QueryClientProvider,
        { client },
        createElement(SidebarProvider, null, createElement(SessionList, { scrollEl, barEl: null, active })),
      ),
    )
  })
  // Let `list_sessions` resolve, mount the virtualized `<li>`s, then let `AgentTree`'s `list_agents` resolve.
  for (let i = 0; i < 4; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0))
    })
  }
  await act(async () => {
    flushResize()
  })
  unmount = async () => {
    await act(async () => root.unmount())
  }
  return scrollEl
}

function readLayout() {
  const ul = document.querySelector<HTMLUListElement>('ul')!
  const items = [...ul.querySelectorAll<HTMLLIElement>(':scope > li')]
    .map((li) => {
      const m = /translateY\((-?\d+(?:\.\d+)?)px\)/.exec(li.style.transform)
      return {
        el: li,
        index: Number(li.dataset.index),
        y: m ? Number(m[1]) : Number.NaN,
        h: naturalHeight(li),
        text: li.textContent?.trim() ?? '',
      }
    })
    .sort((a, b) => a.index - b.index)
  return { totalHeight: Number.parseFloat(ul.style.height), items }
}

function expectTightNonOverlappingLayout(items: ReturnType<typeof readLayout>['items'], totalHeight: number) {
  expect(items.length).toBeGreaterThan(0)
  let expectedY = 0
  for (const item of items) {
    expect(item.y).toBe(expectedY)
    expectedY += item.h
  }
  expect(totalHeight).toBe(expectedY)
}

beforeEach(() => {
  vi.clearAllMocks()
  observers.clear()
  globalThis.ResizeObserver = ControlledResizeObserver as unknown as typeof ResizeObserver
  window.ResizeObserver = ControlledResizeObserver as unknown as typeof ResizeObserver
  listSessionsData = []
  agentsBySession = {}
  useSessions.setState({ sessions: {}, activeSessionsKey: '' })
  usePanes.setState({ leaves: [], focused: null, drag: null })
})

afterEach(async () => {
  await unmount()
  client?.clear()
  observers.clear()
  globalThis.ResizeObserver = OriginalRO
  window.ResizeObserver = OriginalRO
  document.body.innerHTML = ''
})

test('reordering Active sessions with different-height AgentTrees at the same row count never overlaps or leaves stale heights', async () => {
  const s1 = summary('Review and merge', '2026-11-30T10:02:00Z')
  const s2 = summary('Live Decks', '2026-11-30T10:01:00Z')
  const s3 = summary('Theuth docs refresh', '2026-11-30T10:00:00Z')
  listSessionsData = [s1, s2, s3]
  agentsBySession = {
    [s1.id]: [
      agent(s1.id, 'r1', '2026-11-30T10:02:05Z'),
      agent(s1.id, 'r2', '2026-11-30T10:02:04Z'),
      agent(s1.id, 'r3', '2026-11-30T10:02:03Z'),
      agent(s1.id, 'r4', '2026-11-30T10:02:02Z'),
      agent(s1.id, 'r5', '2026-11-30T10:02:01Z'),
    ],
    [s2.id]: [agent(s2.id, 'd1', '2026-11-30T10:01:01Z')],
  }
  // Both s1 and s2 are open in split panes, so both render an AgentTree under Active.
  usePanes.setState({ leaves: [s1.id, s2.id], focused: s1.id })

  await mount(s1.id)
  const before = readLayout()
  // Order: Active (38), s1 (36), t:s1 (5*28+4=144), s2 (36), t:s2 (1*28+4=32), s3 (36)
  expect(before.items.map((i) => i.h)).toEqual([38, 36, 144, 36, 32, 36])
  expectTightNonOverlappingLayout(before.items, before.totalHeight)

  // s2 gets a newer updated_at: rows reorder at the EXACT SAME rows.length (6).
  const reordered = [
    s1,
    { ...s2, updated_at: '2026-11-30T10:05:00Z' },
    s3,
  ]
  listSessionsData = reordered
  await act(async () => {
    client.setQueryData(queryKeys.sessions, reordered)
  })
  await act(async () => {
    flushResize()
  })

  const after = readLayout()
  // New order: Active (38), s2 (36), t:s2 (32), s1 (36), t:s1 (144), s3 (36)
  expect(after.items.map((i) => i.h)).toEqual([38, 36, 32, 36, 144, 36])
  expectTightNonOverlappingLayout(after.items, after.totalHeight)
  // s3 must sit cleanly below t:s1 (38 + 36 + 32 + 36 + 144 = 286), never overlapping t:s1.
  expect(after.items[5]!.y).toBe(286)
})

test('Show more / Show less and live subagent spawns resize the tree row and shift following sessions without overlap', async () => {
  const s1 = summary('Live Decks', '2026-11-30T10:02:00Z')
  const s2 = summary('Theuth docs refresh', '2026-11-30T10:01:00Z')
  listSessionsData = [s1, s2]
  // 6 children -> TREE_CAP (5) shown + "Show more (1)" row = 6 rows (172px)
  const six = Array.from({ length: 6 }, (_, i) => agent(s1.id, `kid-${i + 1}`, `2026-11-30T10:02:0${6 - i}Z`))
  agentsBySession = { [s1.id]: six }
  usePanes.setState({ leaves: [s1.id], focused: s1.id })

  await mount(s1.id)
  const collapsed = readLayout()
  // Active (38), s1 (36), t:s1 (5 kids + Show more = 6*28+4 = 172), s2 (36)
  expect(collapsed.items.map((i) => i.h)).toEqual([38, 36, 172, 36])
  expectTightNonOverlappingLayout(collapsed.items, collapsed.totalHeight)

  const moreBtn = [...document.querySelectorAll('button')].find((b) => b.textContent === 'Show more (1)')!
  expect(moreBtn).toBeDefined()
  await act(async () => {
    moreBtn.click()
  })
  await act(async () => {
    flushResize()
  })

  const expanded = readLayout()
  // Active (38), s1 (36), t:s1 (6 kids + Show less = 7*28+4 = 200), s2 (36)
  expect(expanded.items.map((i) => i.h)).toEqual([38, 36, 200, 36])
  expectTightNonOverlappingLayout(expanded.items, expanded.totalHeight)

  // A 7th child spawns live while expanded -> 7 kids + Show less = 8*28+4 = 228
  await act(async () => {
    useSessions.getState().setChildren(s1.id, [...six, agent(s1.id, 'kid-7', '2026-11-30T10:03:00Z')])
  })
  await act(async () => {
    flushResize()
  })
  const grew = readLayout()
  expect(grew.items.map((i) => i.h)).toEqual([38, 36, 228, 36])
  expectTightNonOverlappingLayout(grew.items, grew.totalHeight)

  // Collapsing back to Show less -> Show more (2) restores 6*28+4 = 172 and shifts s2 back cleanly.
  const lessBtn = [...document.querySelectorAll('button')].find((b) => b.textContent === 'Show less')!
  expect(lessBtn).toBeDefined()
  await act(async () => {
    lessBtn.click()
  })
  await act(async () => {
    flushResize()
  })
  const shrunk = readLayout()
  expect(shrunk.items.map((i) => i.h)).toEqual([38, 36, 172, 36])
  expectTightNonOverlappingLayout(shrunk.items, shrunk.totalHeight)
})

test('every virtualized li row carries px-1.5 so Active session headings align identically instead of bypassing ul padding', async () => {
  const s1 = summary('Review and merge', '2026-11-30T10:02:00Z')
  const s2 = summary('Theuth docs refresh', '2026-11-30T10:01:00Z')
  listSessionsData = [s1, s2]
  agentsBySession = { [s1.id]: [agent(s1.id, 'r1', '2026-11-30T10:02:01Z')] }
  usePanes.setState({ leaves: [s1.id], focused: s1.id })

  await mount(s1.id)
  const ul = document.querySelector<HTMLUListElement>('ul')!
  expect(ul.className).not.toContain('px-1.5')
  const lis = [...ul.querySelectorAll<HTMLLIElement>(':scope > li')]
  expect(lis.length).toBe(4) // Active, s1, t:s1, s2
  for (const li of lis) {
    expect(li.className).toContain('px-1.5')
    expect(li.className).toContain('left-0')
    expect(li.className).toContain('w-full')
  }
})

test('switching open chat away and back after children grow measures live height on remount instead of stale cached height', async () => {
  const s1 = summary('Review and merge', '2026-11-30T10:02:00Z')
  const s2 = summary('Theuth docs refresh', '2026-11-30T10:01:00Z')
  listSessionsData = [s1, s2]
  const one = [agent(s1.id, 'r1', '2026-11-30T10:02:01Z')]
  const five = Array.from({ length: 5 }, (_, i) => agent(s1.id, `r${i + 1}`, `2026-11-30T10:02:0${5 - i}Z`))
  agentsBySession = { [s1.id]: one, [s2.id]: [] }
  usePanes.setState({ leaves: [s1.id], focused: s1.id })

  await mount(s1.id)
  const initial = readLayout()
  // Active (38), s1 (36), t:s1 (1 child = 32), s2 (36)
  expect(initial.items.map((i) => i.h)).toEqual([38, 36, 32, 36])
  expectTightNonOverlappingLayout(initial.items, initial.totalHeight)

  // Switch open chat to s2 (unmounts t:s1; rows.length stays 4: Active, s1, s2, t:s2).
  await act(async () => {
    usePanes.setState({ leaves: [s2.id], focused: s2.id })
  })
  await act(async () => {
    flushResize()
  })

  // While t:s1 is unmounted, s1 grows from 1 child (32px) to 5 children (144px).
  agentsBySession = { [s1.id]: five, [s2.id]: [] }
  await act(async () => {
    useSessions.getState().setChildren(s1.id, five)
  })

  // Switch back to s1: even before ResizeObserver fires, ref mount measures live offsetHeight (144), not stale 32.
  await act(async () => {
    usePanes.setState({ leaves: [s1.id], focused: s1.id })
  })
  const remounted = readLayout()
  expect(remounted.items.map((i) => i.h)).toEqual([38, 36, 144, 36])
  expectTightNonOverlappingLayout(remounted.items, remounted.totalHeight)
})

test('Pinned and lingering Active sections measure async AgentTrees and switching open chat between them never overlaps', async () => {
  const nowIso = new Date().toISOString()
  const hot = summary('hot-events', nowIso, { title: 'Events naming', running: true })
  const lingering = summary('lingering-wb', nowIso, { title: 'Whiteboard lag fix', running: false, finished_at: nowIso })
  const pinned1 = summary('pinned-1', '2026-11-29T10:00:00Z', { title: 'Pinned top', running: false, pinned: true })
  const pinned2 = summary('pinned-2', '2026-11-28T10:00:00Z', { title: 'Why desks go unused', running: false, pinned: true })
  const older = summary('older-1', '2026-11-20T10:00:00Z', { title: 'Older chat', running: false })
  listSessionsData = [hot, lingering, pinned1, pinned2, older]

  // Deferred `list_agents` so `AgentTree` first mounts empty (0px) and populates asynchronously.
  let resolveHot!: (rows: AgentInfo[]) => void
  let resolvePinned!: (rows: AgentInfo[]) => void
  const origListAgents = api.list_agents
  api.list_agents = (session: string) => {
    if (session === hot.id) return new Promise<AgentInfo[]>((r) => { resolveHot = r })
    if (session === pinned2.id) return new Promise<AgentInfo[]>((r) => { resolvePinned = r })
    return origListAgents(session)
  }

  try {
    usePanes.setState({ leaves: [hot.id], focused: hot.id })
    await mount(hot.id)

    // Before `list_agents` resolves: `t:hot` is 0px, no overlap across Active (hot + lingering), Pinned, and Older.
    const beforeAgents = readLayout()
    // Active(38), hot(36), t:hot(0), lingering(36), Pinned(38), pinned1(36), pinned2(36), Older(38), older(36)
    expect(beforeAgents.items.map((i) => i.h)).toEqual([38, 36, 0, 36, 38, 36, 36, 38, 36])
    expectTightNonOverlappingLayout(beforeAgents.items, beforeAgents.totalHeight)

    // `list_agents(hot)` resolves with 2 children (2*28+4 = 60px): lingering row below must shift down cleanly.
    await act(async () => {
      resolveHot([
        agent(hot.id, 'sub-1', nowIso),
        agent(hot.id, 'sub-2', nowIso),
      ])
      await new Promise((r) => setTimeout(r, 0))
    })
    await act(async () => {
      flushResize()
    })
    const hotLoaded = readLayout()
    expect(hotLoaded.items.map((i) => i.h)).toEqual([38, 36, 60, 36, 38, 36, 36, 38, 36])
    expectTightNonOverlappingLayout(hotLoaded.items, hotLoaded.totalHeight)

    // Switch open chat from Active (`hot`) to bottom of Pinned (`pinned2`) at the exact same rows.length (9).
    await act(async () => {
      usePanes.setState({ leaves: [pinned2.id], focused: pinned2.id })
      await new Promise((r) => setTimeout(r, 0))
    })
    await act(async () => {
      flushResize()
    })
    // Before `list_agents(pinned2)` resolves: `t:pinned2` is 0px.
    const switchedEmpty = readLayout()
    // Active(38), hot(36), lingering(36), Pinned(38), pinned1(36), pinned2(36), t:pinned2(0), Older(38), older(36)
    expect(switchedEmpty.items.map((i) => i.h)).toEqual([38, 36, 36, 38, 36, 36, 0, 38, 36])
    expectTightNonOverlappingLayout(switchedEmpty.items, switchedEmpty.totalHeight)

    // `list_agents(pinned2)` resolves with 3 children (3*28+4 = 88px): `Older` section below shifts down without clipping.
    await act(async () => {
      resolvePinned([
        agent(pinned2.id, 'p-1', nowIso),
        agent(pinned2.id, 'p-2', nowIso),
        agent(pinned2.id, 'p-3', nowIso),
      ])
      await new Promise((r) => setTimeout(r, 0))
    })
    await act(async () => {
      flushResize()
    })
    const pinnedLoaded = readLayout()
    expect(pinnedLoaded.items.map((i) => i.h)).toEqual([38, 36, 36, 38, 36, 36, 88, 38, 36])
    expectTightNonOverlappingLayout(pinnedLoaded.items, pinnedLoaded.totalHeight)
  } finally {
    api.list_agents = origListAgents
  }
})

test('scrolling down to a Pinned AgentTree that mounts during scroll measures its real height without overlapping following rows', async () => {
  // Fill Active with enough rows that the Pinned section starts below the 800px viewport + overscan.
  const activeSessions = Array.from({ length: 30 }, (_, i) =>
    summary(`active-${i}`, `2026-11-30T10:${String(59 - i).padStart(2, '0')}:00Z`, { running: true }),
  )
  const pinned = summary('pinned-desks', '2026-11-28T10:00:00Z', { title: 'Why desks go unused', running: false, pinned: true })
  const afterPinned = summary('after-pinned', '2026-11-20T10:00:00Z', { title: 'After pinned', running: false })
  listSessionsData = [...activeSessions, pinned, afterPinned]
  agentsBySession = {
    [pinned.id]: [
      agent(pinned.id, 'k1', '2026-11-28T10:01:00Z'),
      agent(pinned.id, 'k2', '2026-11-28T10:02:00Z'),
      agent(pinned.id, 'k3', '2026-11-28T10:03:00Z'),
    ],
  }
  usePanes.setState({ leaves: [pinned.id], focused: pinned.id })

  const scrollEl = await mount(pinned.id)
  const ul = scrollEl.querySelector<HTMLUListElement>('ul')!
  // In a real browser, the list's viewport rect shifts by `-scrollTop` as the container scrolls.
  ul.getBoundingClientRect = () => ({ top: -scrollEl.scrollTop, left: 0, right: 260, bottom: 800 - scrollEl.scrollTop, width: 260, height: 800, x: 0, y: -scrollEl.scrollTop, toJSON() {} })

  // Scroll down so the Pinned section (including `t:pinned`) enters the virtual window while `isScrolling` is true.
  await act(async () => {
    scrollEl.scrollTop = 900
    scrollEl.dispatchEvent(new Event('scroll'))
    await new Promise((r) => setTimeout(r, 0))
  })
  await act(async () => {
    flushResize()
  })

  const afterScroll = readLayout()
  const pinnedRow = afterScroll.items.find((i) => i.text.includes('Why desks go unused'))!
  const treeRow = afterScroll.items.find((i) => i.index === pinnedRow.index + 1)!
  const nextHeader = afterScroll.items.find((i) => i.index === pinnedRow.index + 2)!
  expect(pinnedRow).toBeDefined()
  expect(treeRow.h).toBe(88) // 3 * 28 + 4
  expect(treeRow.y).toBe(pinnedRow.y + pinnedRow.h)
  expect(nextHeader.y).toBe(treeRow.y + treeRow.h)
})

test('at phone width (isMobile), every row listed under Active or Pinned renders its chip row and drops duplicate line-1 mode markers', async () => {
  const prevMatchMedia = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: query.includes('max-width: 767px'),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  try {
    const now = Date.now()
    const minsAgo = (m: number) => new Date(now - m * 60_000).toISOString()
    const daysAgo = (d: number) => new Date(now - d * 86_400_000).toISOString()
    const sRun = summary('s-run', minsAgo(1), {
      title: 'Deploy zero-downtime migration script',
      project: 'orion',
      memory: 'endless',
      running: true,
      finished_at: minsAgo(1),
    })
    const sOpen1 = summary('s-open-1', minsAgo(18), {
      title: 'Audit shard rebalance latency spikes',
      project: 'enterprise-platform-migration-v2',
      memory: 'epochs',
      running: false,
      finished_at: minsAgo(18),
    })
    const sOpen2 = summary('s-open-2', minsAgo(42), {
      title: 'Token contrast audit for mineral palette',
      project: 'design-system',
      memory: 'endless',
      running: false,
      finished_at: minsAgo(42),
      model: 'google/gemini-3-pro',
    })
    const sJob = summary('s-job', daysAgo(2), {
      title: 'Background job active row',
      project: 'orion',
      memory: 'log',
      running: false,
      finished_at: daysAgo(2),
    })
    const sPin = summary('s-pin-1', daysAgo(1), {
      title: 'Sidebar chip architecture notes',
      project: 'theuth',
      memory: 'log',
      pinned: true,
      running: false,
      finished_at: daysAgo(1),
    })
    const sPlain = summary('s-plain-2', daysAgo(2), {
      title: 'Draft changelog for v0.24 release',
      project: 'theuth',
      memory: 'log',
      pinned: false,
      running: false,
      finished_at: daysAgo(2),
    })
    listSessionsData = [sRun, sOpen1, sOpen2, sJob, sPin, sPlain]
    useSessions.setState({
      sessions: {
        's-run': { ...empty('s-run'), activity: 'tool', running: true },
        's-job': { ...empty('s-job'), jobs: new Set(['j1']) },
      },
      activeSessionsKey: 's-run:1|s-job:1',
    })
    usePanes.setState({ leaves: ['s-open-1', 's-open-2'], focused: 's-open-1' })

    await mount('s-open-1')

    // Every row in Active (hot or lingering) or Pinned must render its chip row at phone width.
    for (const id of ['s-run', 's-open-1', 's-open-2', 's-job', 's-pin-1']) {
      const link = document.querySelector<HTMLAnchorElement>(`a[href="/c/${id}"]`)!
      expect(link, `row ${id} should render`).not.toBeNull()
      expect(link.querySelector('[data-session-chips]'), `row ${id} should show chip row at phone width`).not.toBeNull()
    }

    // Two-row rows must NOT duplicate the context-mode marker on line 1.
    for (const id of ['s-run', 's-open-1', 's-open-2', 's-job', 's-pin-1']) {
      const link = document.querySelector<HTMLAnchorElement>(`a[href="/c/${id}"]`)!
      expect(link.querySelector('[aria-label="Fractal context"]'), `row ${id} should not duplicate Fractal marker on line 1`).toBeNull()
      expect(link.querySelector('[aria-label="Log context"]'), `row ${id} should not duplicate Log marker on line 1`).toBeNull()
    }

    // One-line unpinned inactive row stays one-line (no chip row) and keeps its line-1 mode marker.
    const plainLink = document.querySelector<HTMLAnchorElement>('a[href="/c/s-plain-2"]')!
    expect(plainLink).not.toBeNull()
    expect(plainLink.querySelector('[data-session-chips]')).toBeNull()
    expect(plainLink.querySelector('[aria-label="Log context"]')?.textContent).toBe('log')
  } finally {
    window.matchMedia = prevMatchMedia
  }
})
