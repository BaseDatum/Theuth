import type * as Rpc from '@/lib/rpc'
import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { TooltipProvider } from '@/components/ui/tooltip'
import { usePanes } from '@/lib/panes'
import { openPopout } from '@/lib/popout'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { JobView, ObservedMeta, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { useSessions } from '@/store/sessions'
import type { UiEvent } from '@/store/ui-events'
import type { KernelState } from '@/rpc/bindings/method.cells.output'
import { backgroundColors } from '@/lib/background-colors'
import { makeArtifacts } from '@/dev/artifacts-data'
import { DOC_DASH_KINDS, type SessionDoc, type SessionDocsByKind } from '@/lib/chat-docs-types'
import { cells } from '@/components/cells/store'
import { BackgroundArea, countdown } from './BackgroundArea'
import { stripRows } from '@/lib/session-tree'

const docsMock = vi.hoisted(() => {
  const empty: SessionDocsByKind = { note: [], board: [], whiteboard: [], deck: [], notebook: [] }
  let value: SessionDocsByKind | null = null
  const listeners = new Set<() => void>()
  return {
    empty,
    get: () => value ?? empty,
    set: (next: SessionDocsByKind | null) => {
      value = next
      for (const l of listeners) l()
    },
    subscribe: (l: () => void) => {
      listeners.add(l)
      return () => { listeners.delete(l) }
    },
  }
})
vi.mock('@/lib/chat-docs', async (original) => {
  const React = await vi.importActual<typeof import('react')>('react')
  const mod = await original<typeof import('@/lib/chat-docs')>()
  return {
    ...mod,
    useSessionDocs: () => React.useSyncExternalStore(docsMock.subscribe, docsMock.get),
  }
})
const makeDocs = (part: Partial<SessionDocsByKind> = {}): SessionDocsByKind => ({
  note: [],
  board: [],
  whiteboard: [],
  deck: [],
  notebook: [],
  ...part,
})

const navigate = vi.fn()
vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
  useRouter: () => undefined,
  Link: ({ to, params, ...props }: ComponentProps<'a'> & { to: string; params: Record<string, string> }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/components/ui/sidebar', () => ({ useSidebar: () => ({ isMobile: false }) }))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))
vi.mock('@/lib/popout', () => ({ POPOUT: null, canPopout: () => true, openPopout: vi.fn(async () => {}) }))
// Every engine method is there: the tray's panels pass their capability gates.
vi.mock('@/rpc/discovery', async (original) => ({ ...(await original<object>()), supports: () => true }))
const jobs: JobView[] = [
  { session: 's1', id: 'j1', command: 'mbx test -p tools', state: 'running', secs: 41, log: '/log', tail: '', name: null, pty: false },
  { session: 's1', id: 'j2', command: 'python3 -q', state: 'running', secs: 62, log: '/log', tail: '', name: null, pty: true },
]
let kernels: KernelState[] = []
let sessionSummaries: SessionSummary[] = []
const kernel = (spec: KernelState['id']['spec'], label: string, phase: KernelState['phase'], cwd: string | null = null): KernelState => ({ id: { scope: { type: 'session', id: 's1' }, spec, instance: 0 }, phase, label, cwd, env_warning: null })
const summary = (id: string, title: string, parent: string | null = null, observed: ObservedMeta | null = null): SessionSummary => receiveComponent('method.agent.output.SessionSummary', {
  id, created_at: '2026-11-24T10:00:00Z', updated_at: '2026-11-24T10:00:00Z', title, tags: [], model: 'm',
  parent, name: null, effort: null, agent: null, cwd: null, pinned: false, archived: false, project: null, notebook: null,
  retention: 'durable', running: false, owner: '', epoch: 1, memory: 'epochs', here: true, observed,
})
const api = {
  list_sessions: vi.fn(async () => sessionSummaries),
  list_jobs: vi.fn(async () => jobs),
  cancel_job: vi.fn(async (_session: string, _id: string) => {}),
  cancel_reminder: vi.fn(async (_session: string, _id: string) => {}),
  cell_state: vi.fn(async () => ({ cells: [], kernels })),
}
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => api }))

const tick = () => {
  const { promise, resolve } = Promise.withResolvers<void>()
  setTimeout(resolve, 0)
  return promise
}
const run = (fn: () => unknown) => act(async () => { await fn(); await tick() })
const body = () => document.body.textContent ?? ''
const button = (name: string) => [...document.querySelectorAll('button')].find((b) => b.getAttribute('aria-label') === name || b.textContent?.startsWith(name))!
const click = (name: string) => run(() => button(name).click())
const child = (id = 'child', state: 'running' | 'approval' = 'running') => receiveComponent('method.agent.output.AgentInfo', {
  id, parent: 's1', depth: 1, name: id, agent: null, model: 'test-model', state: state === 'approval' ? { state, tool: 'shell' } : { state }, started_at: new Date(Date.now() - 12_000).toISOString(), finished_at: null, last: '',
})
function populate() {
  const st = useSessions.getState()
  st.setChildren('s1', [child(), child('approval', 'approval')])
  st.applyEvents([
    { type: 'TodoChanged', session: 's1', snapshot: { version: 1, source: 'native', items: [{ text: 'land background strip', status: 'in_progress', reason: null }] } },
    { type: 'JobStarted', session: 's1', id: 'j1', command: 'mbx test -p tools', kind: 'shell', call_id: 'c1', log: '/log', name: null, pty: false },
    { type: 'JobStarted', session: 's1', id: 'j2', command: 'python3 -q', kind: 'pty', call_id: 'c2', log: '/log', name: null, pty: true },
    { type: 'ReminderSet', session: 's1', id: 'r1', message: 'check the build', set_at: Math.floor(Date.now() / 1000), fires_at: Math.floor(Date.now() / 1000) + 61, seconds: 61 },
  ])
}
let unmount = async () => {}
let client: QueryClient
async function mount(element: ReactNode = createElement(BackgroundArea, { session: 's1' })) {
  const host = document.createElement('div')
  document.body.append(host)
  const root = createRoot(host)
  client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } })
  await run(() => root.render(createElement(QueryClientProvider, { client, children: createElement(TooltipProvider, null, element) })))
  unmount = () => run(() => root.unmount())
}
beforeEach(() => {
  vi.clearAllMocks()
  docsMock.set(null)
  useSessions.setState({ sessions: {} })
  usePanes.setState({ focused: 's1', drag: null })
  api.list_jobs.mockResolvedValue(jobs)
  sessionSummaries = []
})
afterEach(async () => {
  await unmount()
  client?.clear()
  document.body.innerHTML = ''
  vi.useRealTimers()
  docsMock.set(null)
  kernels = []
  sessionSummaries = []
  cells.setState({ scopes: {} })
})

test('grabber absent without a plan or live work; each category alone reveals it', async () => {
  await mount()
  expect(document.querySelector('button')).toBeNull()
  await run(() => useSessions.getState().setChildren('s1', [child()]))
  expect(button('Show background activity')).toBeDefined()
  await run(() => useSessions.getState().setChildren('s1', []))
  expect(document.querySelector('button')).toBeNull()
  for (const event of [
    { type: 'TodoChanged', session: 's1', snapshot: { version: 1, source: 'native', items: [{ text: 'plan', status: 'pending', reason: null }] } },
    { type: 'JobStarted', session: 's1', id: 'j1', command: 'make', kind: 'shell', call_id: 'c1', log: '/log', name: null, pty: false },
    { type: 'JobStarted', session: 's1', id: 'j2', command: 'python', kind: 'pty', call_id: 'c2', log: '/log', name: null, pty: true },
    { type: 'ReminderSet', session: 's1', id: 'r1', message: 'check', set_at: 1, fires_at: 61, seconds: 60 },
  ] satisfies UiEvent[]) {
    await run(() => { useSessions.setState({ sessions: {} }); useSessions.getState().applyEvents([event]) })
    expect(button('Show background activity')).toBeDefined()
  }
})

test('area hidden by default; cards ordered and collapsed; todo and subagent bodies open above their headers', async () => {
  populate()
  await mount()
  expect(body()).toBe('')
  expect(api.list_jobs).not.toHaveBeenCalled()
  await click('Show background activity')
  const headers = [...document.querySelectorAll('button[data-slot="collapsible-trigger"]')]
  expect(headers.map((b) => b.textContent?.match(/^(To-do|Subagents|Jobs|Reminders)/)?.[0])).toEqual(['To-do', 'Subagents', 'Jobs', 'Reminders'])
  expect(headers.every((b) => b.getAttribute('aria-expanded') === 'false')).toBe(true)
  expect(body()).not.toContain('test-model')
  await click('To-do')
  const todoHeader = button('To-do')
  expect(todoHeader.parentElement?.textContent?.indexOf('[in progress]')).toBeLessThan(todoHeader.parentElement?.textContent?.indexOf('To-do') ?? 0)
  await click('Subagents')
  expect(body()).toContain('test-model')
  expect(body()).toContain('waiting on approval')
  expect(document.querySelector('a[href="/c/child"]')).not.toBeNull()
  await click('Hide background activity')
  expect(body()).toBe('')
  await click('Show background activity')
  expect(button('Subagents').getAttribute('aria-expanded')).toBe('true')
})

test('Subagents card: a harness child reads `omp · <model>`, a native one its model, none known `model unknown`, never the harness alone; live events re-render the row', async () => {
  const st = useSessions.getState()
  st.ensure('s1')
  st.applyEvents([
    { type: 'SubagentSpawned', parent: 's1', child: 'scout', name: 'scout', cap: null, agent: null, model: 'anthropic/claude-fable-5-1' },
    { type: 'SubagentSpawned', parent: 's1', child: 'reviewer', name: 'reviewer', cap: null, agent: 'omp', model: 'openai/gpt-6.1-sol' },
    { type: 'SubagentSpawned', parent: 's1', child: 'worker', name: 'worker', cap: null, agent: 'omp', model: null },
    { type: 'SubagentSpawned', parent: 's1', child: 'blank', name: 'blank', cap: null, agent: null, model: null },
  ])
  await mount()
  await click('Show background activity')
  await click('Subagents')
  const slot = (id: string) => document.querySelector(`a[href="/c/${id}"] span.block.text-fg-tertiary`)?.textContent
  const slots = () => ['scout', 'reviewer', 'worker', 'blank'].map(slot)
  expect(slots()).toEqual(['anthropic/claude-fable-5-1', 'omp · openai/gpt-6.1-sol', 'omp · model unknown', 'model unknown'])
  // The harness reports its model: the parent's row follows with no reload, the dot's title too.
  await run(() => st.applyEvents([{ type: 'HarnessModelChanged', session: 'worker', model: 'openai/gpt-6.1-mini' }]))
  expect(slot('worker')).toBe('omp · openai/gpt-6.1-mini')
  expect(document.querySelector('a[href="/c/worker"]')?.getAttribute('title')).toBe('worker · running · omp · openai/gpt-6.1-mini')
  // A native child switched model.
  await run(() => st.applyEvents([{ type: 'ModelChanged', session: 'scout', model: 'anthropic/claude-opus-5-5' }]))
  expect(slot('scout')).toBe('anthropic/claude-opus-5-5')
  // A roster snapshot without the model keeps the one the child reported.
  await run(() => st.setChildren('s1', [receiveComponent('method.agent.output.AgentInfo', { id: 'worker', parent: 's1', depth: 1, name: 'worker', agent: 'omp', model: '', state: { state: 'running' }, started_at: new Date().toISOString(), finished_at: null, last: '' })]))
  expect(slot('worker')).toBe('omp · openai/gpt-6.1-mini')
  expect(slots().filter((s) => s === 'omp')).toEqual([])
})

test('Jobs fetch only while visible and expanded, poll every two seconds, tick, kill and open the full sheet; a PTY is never a job row', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
  populate()
  await mount()
  await click('Show background activity')
  expect(api.list_jobs).not.toHaveBeenCalled()
  await click('Jobs')
  await run(() => undefined)
  expect(api.list_jobs).toHaveBeenCalledTimes(1)
  expect(body()).toContain('41s')
  expect(document.querySelector('[title="mbx test -p tools"]')).not.toBeNull()
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); await tick() })
  expect(body()).toContain('42s')
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); await tick() })
  expect(api.list_jobs).toHaveBeenCalledTimes(2)
  await click('Kill')
  expect(api.cancel_job).toHaveBeenCalledWith('s1', 'j1')
  // `list_jobs` also returns the PTY j2: it is a terminal, so the Jobs card never lists it.
  expect(document.querySelector('[title="python3 -q"]')).toBeNull()
  expect(document.querySelector('a[aria-label="Open terminal j2"]')).toBeNull()
  expect([...document.querySelectorAll('button')].filter((b) => b.textContent === 'Kill')).toHaveLength(1)
  const opened = vi.fn()
  window.addEventListener('theuth:open', opened)
  await click('All jobs in ⋯ › Jobs')
  expect(opened.mock.calls[0]?.[0].detail).toBe('jobs')
  window.removeEventListener('theuth:open', opened)
  await click('Jobs')
  const calls = api.list_jobs.mock.calls.length
  await act(async () => { await vi.advanceTimersByTimeAsync(4000); await tick() })
  expect(api.list_jobs).toHaveBeenCalledTimes(calls)
  await click('Jobs')
  await click('Hide background activity')
  const hiddenCalls = api.list_jobs.mock.calls.length
  await act(async () => { await vi.advanceTimersByTimeAsync(4000); await tick() })
  expect(api.list_jobs).toHaveBeenCalledTimes(hiddenCalls)
})

test('reminder countdown ticks to due now and Cancel removes it; /todos toggles the whole area', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
  populate()
  await mount()
  await run(() => window.dispatchEvent(new CustomEvent('theuth:open', { detail: 'todos' })))
  await click('Reminders')
  expect(body()).toContain('check the build')
  expect(body()).toContain('1:01')
  await act(async () => { await vi.advanceTimersByTimeAsync(61_000); await tick() })
  expect(body()).toContain('due now')
  await click('Cancel')
  expect(api.cancel_reminder).toHaveBeenCalledWith('s1', 'r1')
  expect(body()).not.toContain('check the build')
  expect(body()).not.toContain('Reminders')
})

test('dashes flank the grabber in palette order, cap each category, blink on output and target the right surfaces', async () => {
  populate()
  const st = useSessions.getState()
  st.setChildren('s1', Array.from({ length: 26 }, (_, i) => child(`child${i}`, i === 0 ? 'approval' : 'running')))
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, jobs: new Set(Array.from({ length: 27 }, (_, i) => `j${i}`)), terminals: new Set(), ptys: new Set(Array.from({ length: 25 }, (_, i) => `pty${i}`)), reminders: new Set(Array.from({ length: 28 }, (_, i) => `r${i}`)) } } }))
  await mount(createElement(BackgroundArea, { session: 's1', trailing: createElement('span', null, 'Advisor idle') }))
  const groups = [...document.querySelectorAll('div[aria-label]')]
  expect(groups.map((g) => g.getAttribute('aria-label'))).toEqual(['26 subagents active', '27 jobs', '25 terminals', '28 reminders'])
  expect(groups.map((g) => g.querySelectorAll('a,button').length)).toEqual([24, 24, 24, 24])
  // "+N" at each side's outer end: left of the subagents, right of each right-side category.
  expect(groups[0]?.firstElementChild?.textContent).toBe('+2')
  expect(groups.slice(1).map((g) => g.lastElementChild?.textContent)).toEqual(['+3', '+1', '+4'])
  expect(groups.map((g) => g.querySelector('.activity-dash')?.className)).toEqual([expect.stringContaining('bg-warning'), expect.stringContaining('bg-project-lapis'), expect.stringContaining('border-foreground'), expect.stringContaining('bg-project-plum')])
  expect(groups.every((g) => [...g.querySelectorAll('.activity-dash')].every((d) => d.className.split(' ').includes('h-[5px]') && d.className.split(' ').includes('w-4')))).toBe(true)
  expect(groups[0]?.querySelectorAll('.bg-project-malachite').length).toBe(23)
  expect(document.querySelectorAll('[role="separator"]')).toHaveLength(0)
  // One row: [subagents] [grabber] [jobs · terminals · reminders, then the Advisor pill].
  const grabber = button('Show background activity')
  const row = grabber.parentElement!
  expect([...row.children].indexOf(grabber)).toBe(1)
  expect(row.children[0]?.contains(groups[0]!)).toBe(true)
  expect(groups.slice(1).every((g) => row.children[2]?.contains(g))).toBe(true)
  expect(row.children[2]?.lastElementChild?.textContent).toBe('Advisor idle')
  expect(document.querySelector('a[aria-label^="child0"]')?.getAttribute('href')).toBe('/c/child0')
  expect(document.querySelector('a[aria-label^="child0"]')?.className).toContain('subagent-dash-in')
  await click('Job j1 · show running jobs')
  expect(useSessions.getState().sessions.s1).toMatchObject({ todosShown: true, jobsExpanded: true, remindersExpanded: false })
  // The panel opens above the row: it hangs from the anchor right before it.
  const panel = document.getElementById('background-s1')!
  expect(panel.parentElement!.nextElementSibling).toBe(row)
  await click('Reminder r1 · check the build')
  expect(useSessions.getState().sessions.s1?.remindersExpanded).toBe(true)
  await run(() => (document.querySelector('a[aria-label^="Terminal pty0"]') as HTMLAnchorElement).click())
  expect(openPopout).toHaveBeenCalledWith({ kind: 'pty', session: 's1', job: 'pty0' })
  const before = groups[1]?.querySelector('button[aria-label^="Job j1 "] .activity-dash')
  await run(() => st.applyEvents([{ type: 'JobOutput', session: 's1', id: 'j1', chunk: 'output' }]))
  const after = groups[1]?.querySelector('button[aria-label^="Job j1 "] .activity-dash')
  expect(after).not.toBe(before)
  expect(after?.className).toContain('subagent-blink')
  expect(groups[3]?.querySelector('.subagent-blink')).toBeNull()
})

test('artifacts left the header for the bar: one narrow sand dash opens the tray\'s Artifacts card, whose rows and Newest row open them', async () => {
  Element.prototype.scrollIntoView = vi.fn()
  const st = useSessions.getState()
  st.ensure('s1')
  const at = Math.floor(Date.now() / 1000)
  const art = (n: number) => ({ id: `a${n}`, session: 's1', call_id: `c${n}`, name: `a${n}.md`, title: `report ${n}`, kind: 'markdown' as const, mime: 'text/markdown', bytes: 10, version: 1, path: `/a${n}.md`, source: null, preview: null, pages: null, origin: null, project: null, created_at: at - (3 - n) * 60 })
  st.setArtifacts('s1', [art(1), art(2)])
  await mount()
  const dashes = [...document.querySelectorAll<HTMLButtonElement>('div[aria-label="1 artifacts"] button')]
  expect(dashes.map((d) => d.getAttribute('aria-label'))).toEqual(['Artifacts · 2 names · 2 files · show artifacts'])
  expect(dashes[0]!.querySelector('.activity-dash')!.className.split(' ')).toEqual(expect.arrayContaining(['bg-project-sand', 'w-[11px]']))
  // The opened tray holds the card, not an Artifacts tile: folded to its header until the dash opens it.
  // jsdom has no layout: give the card's scroller a height, or its virtual list shows nothing.
  const offset = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(288)
  const clientH = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockReturnValue(288)
  try {
    await click('Show background activity')
    expect(document.querySelectorAll('[data-tray-tiles] > *')).toHaveLength(0)
    expect(useSessions.getState().sessions.s1?.artifactsExpanded).toBe(false)
    await run(() => dashes[0]!.click())
    expect(useSessions.getState().sessions.s1?.artifactsExpanded).toBe(true)
    const card = document.querySelector('[data-artifacts-card]')!
    expect(card.querySelector('button[data-slot="collapsible-trigger"]')!.textContent).toBe('Artifacts2 names · 2 files')
    const rows = [...card.querySelectorAll('li button')].map((b) => b.textContent)
    expect(rows).toEqual([expect.stringMatching(/^report 2(now|\d+[mhd])$/), expect.stringMatching(/^report 1(now|\d+[mhd])$/)])
    expect(card.querySelector('[data-newest]')!.textContent).toBe('Newest:report 2· open')
    await run(() => (card.querySelectorAll('li button')[1] as HTMLButtonElement).click())
    expect(useSessions.getState().sessions.s1?.artifactPanel).toBe('c1')
    await run(() => card.querySelector<HTMLButtonElement>('[data-newest]')!.click())
    expect(useSessions.getState().sessions.s1?.artifactPanel).toBe('c2')
  } finally {
    offset.mockRestore()
    clientH.mockRestore()
  }
})

test('a long session\'s 2,000 artifacts (50 versions of one name) are ONE Artifacts dash, not a dash per artifact', async () => {
  Element.prototype.scrollIntoView = vi.fn()
  const st = useSessions.getState()
  st.ensure('s1')
  st.setArtifacts('s1', makeArtifacts())
  await mount()
  const dashes = [...document.querySelectorAll<HTMLButtonElement>('[data-dash-row] button[aria-label^="Artifact"]')]
  expect(dashes).toHaveLength(1)
  expect(dashes[0]!.getAttribute('aria-label')).toBe('Artifacts · 1,301 names · 2,000 files · show artifacts')
  expect(document.querySelector('[data-dash-row] div[aria-label="1 artifacts"]')).not.toBeNull()
  expect(document.querySelectorAll('[data-dash-row] .activity-dash')).toHaveLength(1)
  // Clicking it opens the tray with the Artifacts card expanded; nothing is opened in a panel.
  await run(() => dashes[0]!.click())
  expect(useSessions.getState().sessions.s1).toMatchObject({ todosShown: true, artifactsExpanded: true })
  expect(useSessions.getState().sessions.s1?.artifactPanel).toBeFalsy()
})

test('the Artifacts dash is absent at zero artifacts and pulses once when the count grows', async () => {
  const st = useSessions.getState()
  st.ensure('s1')
  st.setArtifacts('s1', [])
  await mount()
  expect(document.querySelector('[data-dash-row] button[aria-label^="Artifact"]')).toBeNull()
  await run(() => st.setArtifacts('s1', makeArtifacts(3)))
  // Appearing is not growing: the first sight is quiet.
  expect(document.querySelector('[data-dash-row] button[aria-label^="Artifact"] .dash-pulse')).toBeNull()
  await run(() => st.setArtifacts('s1', makeArtifacts(4)))
  expect(document.querySelector('[data-dash-row] button[aria-label^="Artifact"] .dash-pulse')).not.toBeNull()
  await run(() => st.setArtifacts('s1', makeArtifacts(4)))
  expect(document.querySelector('[data-dash-row] button[aria-label^="Artifact"] .dash-pulse')).not.toBeNull()
})

test('many dashes wrap upward (wrap-reverse) inside the pane instead of running off its sides; order and the bottom row stay', async () => {
  populate()
  const st = useSessions.getState()
  st.setChildren('s1', Array.from({ length: 24 }, (_, i) => child(`child${i}`)))
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, jobs: new Set(Array.from({ length: 24 }, (_, i) => `j${i}`)), reminders: new Set(Array.from({ length: 24 }, (_, i) => `r${i}`)) } } }))
  await mount(createElement(BackgroundArea, { session: 's1', trailing: createElement('span', null, 'Advisor idle') }))
  const cls = (el: Element | null | undefined) => (el?.getAttribute('class') ?? '').split(/\s+/)
  const row = document.querySelector('[data-dash-row]')!
  // The bar sits level with the bottom (first) row of dashes, however many rows stack above.
  expect(cls(row)).toContain('items-end')
  expect(cls(row)).toContain('grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)]')
  const groups = [...row.querySelectorAll('div[aria-label]')]
  expect(groups.map((g) => g.getAttribute('aria-label'))).toEqual(['24 subagents active', '24 jobs', '1 terminals', '24 reminders'])
  // Every dash run and the right side's run of groups wrap upward and may shrink; nothing clips or scrolls sideways.
  const right = groups[1]!.parentElement!
  for (const el of [...groups, right]) {
    expect(cls(el)).toContain('flex-wrap-reverse')
    expect(cls(el)).toContain('min-w-0')
    expect(cls(el)).not.toContain('shrink-0')
  }
  expect(cls(groups[0])).toContain('justify-end')
  for (const el of [row, ...row.querySelectorAll('*')]) {
    expect(cls(el).filter((c) => /^overflow-(x-)?(auto|scroll|hidden)$/.test(c))).toEqual([])
  }
  // DOM order is the reading order: the first dashes fill the bottom row, overflow continues above left to right.
  const spawned = stripRows(useSessions.getState().sessions.s1!.children).shown.map((r) => `/c/${r.id}`)
  expect([...groups[0]!.querySelectorAll('a')].map((a) => a.getAttribute('href'))).toEqual(spawned)
  // Tap targets keep their height; rows stack 12 px apart.
  const hit = groups[1]!.querySelector('button')!
  expect(cls(hit)).toEqual(expect.arrayContaining(['h-6', '-my-1']))
  await click('Job j3 · show running jobs')
  expect(useSessions.getState().sessions.s1).toMatchObject({ todosShown: true, jobsExpanded: true })
})

test.each([[60, 0, '1:00'], [3601, 0, '1:00:01'], [61, 500, '1:01'], [1, 1001, 'due now'], [1, 2000, 'due now']])('countdown(%s, %s)', (at, now, expected) => {
  expect(countdown(Number(at), Number(now))).toBe(expected)
})

test('a quiet terminal keeps its dash until exit; the Advisor pill can render alone', async () => {
  populate()
  await mount(createElement(BackgroundArea, { session: 's1', trailing: createElement('span', null, 'Advisor idle') }))
  await run(() => useSessions.getState().applyEvents([{ type: 'JobIdle', session: 's1', id: 'j2', command: 'python3 -q', name: null, nudge: 1, quiet_secs: 1, secs: 2, user_typed_secs: null, why: '', output: '' }]))
  expect(document.querySelector('a[aria-label="Terminal j2 · open terminal"]')).not.toBeNull()
  await run(() => useSessions.getState().applyEvents([{ type: 'JobFinished', session: 's1', id: 'j2', command: 'python3 -q', kind: 'pty', exit: 'killed', secs: 2, output: '', inline: false, pty: true }]))
  expect(document.querySelector('a[aria-label="Terminal j2 · open terminal"]')).toBeNull()
  await run(() => useSessions.setState({ sessions: {} }))
  expect(body()).toBe('Advisor idle')
  expect(document.querySelector('button')).toBeNull()
})

// Whiteboards moved into the single document dash group + Whiteboards tray card (no per-whiteboard dashes or tile).
const WB1 = '01jabcdefghjkmnpqrstvwxyz1'
const WB2 = '01jabcdefghjkmnpqrstvwxyz2'
const wbTool = (callId: string, name: string, output: string) => ({ id: callId, kind: 'tool' as const, callId, name, args: {}, pending: false, child: callId.includes('.'), result: { output, isError: false, files: [] } })
function transcript(...entries: ReturnType<typeof wbTool>[]) {
  const st = useSessions.getState()
  st.ensure('s1')
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, entries } } }))
}
const created = (doc: string, title: string) => `created whiteboard "${title}" ${doc} — show it to the user with show_whiteboard("${doc}")\ntheuth://whiteboards/${doc}\n0 cards`
const shown = (doc: string, title: string) => `opened whiteboard "${title}"\ntheuth://whiteboards/${doc}\n2 cards`

test('whiteboards are no longer drawn per item or as a tray tile: one nile dotted doc dash and one Whiteboards card', async () => {
  Element.prototype.scrollIntoView = vi.fn()
  transcript(wbTool('c1.1', 'wb_create', created(WB1, 'Checkout ideas')), wbTool('c2', 'show_whiteboard', shown(WB2, 'Pricing')))
  docsMock.set(makeDocs({
    whiteboard: [
      { kind: 'whiteboard', id: WB2, title: 'Pricing', action: 'opened', entryId: 'c2' },
      { kind: 'whiteboard', id: WB1, title: 'Checkout ideas', action: 'created', entryId: 'c1.1' },
    ],
  }))
  await mount()
  // No legacy per-whiteboard dash group from SubagentStrip.
  expect(document.querySelector('div[aria-label="2 whiteboards"]')).toBeNull()
  // Exactly one whiteboard dash in the doc dashes group, with the W1 nile dot grid.
  const dashes = document.querySelectorAll('[data-doc-dash="whiteboard"]')
  expect(dashes).toHaveLength(1)
  expect(dashes[0]!.getAttribute('title')).toBe('2 whiteboards')
  expect(dashes[0]!.querySelector('.activity-dash')!.className.split(' ')).toEqual(expect.arrayContaining(['bg-project-nile', 'bg-size-[4px_5px]', 'w-4', 'h-[5px]']))
  // Clicking the dash opens the tray with the Whiteboards card expanded; no duplicate Whiteboard tile exists.
  await run(() => (dashes[0] as HTMLButtonElement).click())
  expect(document.querySelector('[data-tray-tiles]')).toBeNull()
  expect(button('Whiteboards · 2').getAttribute('aria-expanded')).toBe('true')
  const rows = [...document.querySelectorAll('[data-doc-card="whiteboard"] ul[aria-label="Whiteboards"] > li')]
  expect(rows).toHaveLength(2)
  expect(rows[0]!.textContent).toContain('Pricing')
  expect(rows[0]!.textContent).toContain('opened')
  expect(rows[1]!.textContent).toContain('Checkout ideas')
  expect(rows[1]!.textContent).toContain('created')
  // Clicking a row opens it via useOpenWhiteboard (no tile host here -> /whiteboards/$id).
  await run(() => (rows[0]!.querySelector('button') as HTMLButtonElement).click())
  expect(navigate).toHaveBeenLastCalledWith({ to: '/whiteboards/$id', params: { id: WB2 }, search: { session: 's1' } })
})

test('kernels left the chat for the bar: K1 dashes after terminals, pulsing while busy; a dash reveals the Kernels card with every row and its actions; its header toggles it', async () => {
  kernels = [kernel({ type: 'shell', kind: 'zsh', path: '/bin/zsh' }, 'zsh 5.9', 'busy', '/Users/sky/work'), kernel({ type: 'python', path: '/usr/bin/python3' }, '.venv 3.12', 'ready'), kernel({ type: 'monty' }, 'Monty', 'closed')]
  useSessions.getState().ensure('s1')
  await mount()
  // Kernels alone keep the bar.
  expect(button('Show background activity')).toBeDefined()
  await run(() => useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, ptys: new Set(['pty0']), reminders: new Set(['r0']) } } })))
  const groups = [...document.querySelectorAll('[data-dash-row] div[aria-label]')]
  expect(groups.map((g) => g.getAttribute('aria-label'))).toEqual(['1 terminals', '2 kernels', '1 reminders'])
  const dashes = [...groups[1]!.querySelectorAll('button')]
  expect(dashes.map((d) => d.getAttribute('aria-label'))).toEqual(['Kernel zsh 5.9 · busy · show kernels', 'Kernel .venv 3.12 · idle · show kernels'])
  const cls = dashes.map((d) => d.querySelector('.activity-dash')!.className.split(' '))
  for (const c of cls) expect(c).toEqual(expect.arrayContaining([backgroundColors.kernels.bg, 'w-4', 'h-[5px]']))
  expect(backgroundColors.kernels.bg).toContain('var(--project-faience)_0_30%,transparent_30%_35%')
  expect(cls[0]).toContain('motion-safe:animate-pulse')
  expect(cls[1]).not.toContain('motion-safe:animate-pulse')
  await run(() => dashes[0]!.click())
  expect(useSessions.getState().sessions.s1).toMatchObject({ todosShown: true, kernelsExpanded: true, jobsExpanded: false })
  const panel = document.getElementById('background-s1')!
  const section = panel.querySelector('[role="region"][aria-label="Kernels"]')!
  expect(section.textContent).toContain('zsh 5.9 · busy')
  expect(section.textContent).toContain('/Users/sky/work')
  expect(section.textContent).toContain('.venv 3.12 · idle')
  expect(section.textContent).not.toContain('Monty')
  expect([...section.querySelectorAll('button')].filter((b) => b.textContent === 'Restart')).toHaveLength(2)
  expect([...section.querySelectorAll('button')].filter((b) => b.textContent === 'Close')).toHaveLength(2)
  // The card sits before Reminders; its header says how many are live and busy. A lone terminal opens no Jobs card,
  // and the Kernels card is the category's only row (no duplicate tile).
  const headers = [...panel.querySelectorAll('button[data-slot="collapsible-trigger"]')].map((b) => b.textContent)
  expect(headers).toEqual(['Kernels2 live · 1 busy', expect.stringMatching(/^Reminders/)])
  expect([...panel.querySelectorAll('[data-tray-tiles] > *')].find((t) => t.textContent?.startsWith('Kernels'))).toBeUndefined()
  expect([...section.querySelectorAll('[data-category-mark]')]).toHaveLength(2)
  const header = [...panel.querySelectorAll<HTMLButtonElement>('button[data-slot="collapsible-trigger"]')].find((b) => b.textContent?.startsWith('Kernels'))!
  expect(header.getAttribute('aria-expanded')).toBe('true')
  await run(() => header.click())
  expect(useSessions.getState().sessions.s1?.kernelsExpanded).toBe(false)
  expect(panel.querySelector('[role="region"][aria-label="Kernels"]')).toBeNull()
})

test('Folded Horizon warp: animates in as the exact reverse of close, stays mounted through warp-down exit, then unmounts', async () => {
  const rect = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
    x: 0, y: 0, width: 640, height: 220, top: 0, left: 0, right: 640, bottom: 220, toJSON: () => ({}),
  })
  try {
    populate()
    await mount()
    vi.useFakeTimers()
    expect(document.getElementById('background-s1')).toBeNull()

    await act(async () => { button('Show background activity').click() })
    const row = document.querySelector('[data-dash-row]')!
    expect(row.getAttribute('data-open')).toBe('true')
    const panel = document.getElementById('background-s1')!
    expect(panel.querySelector('.horizon-stage')?.className).toContain('horizon-in')
    expect(panel.style.height).toBe('220px')
    expect(panel.style.transition).toBe('height 320ms cubic-bezier(0.15, 0.7, 0.45, 0.95)')

    await act(async () => { vi.advanceTimersByTime(350) })
    expect(panel.style.height).toBe('')
    expect(panel.querySelector('.horizon-stage')?.className).not.toContain('horizon-in')

    await act(async () => { button('Hide background activity').click() })
    expect(row.getAttribute('data-open')).toBeNull()
    expect(panel.getAttribute('aria-hidden')).toBe('true')
    expect(panel.querySelector('.horizon-stage')?.className).toContain('horizon-out')
    expect(panel.style.height).toBe('0px')
    expect(panel.style.transition).toBe('height 320ms cubic-bezier(0.55, 0.05, 0.85, 0.3)')

    await act(async () => { vi.advanceTimersByTime(350) })
    expect(document.getElementById('background-s1')).toBeNull()
  } finally {
    vi.useRealTimers()
    rect.mockRestore()
  }
})

test('Folded Horizon open measures untransformed offsetHeight rather than transformed getBoundingClientRect', async () => {
  const rect = vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
    x: 0, y: 0, width: 640, height: 63, top: 0, left: 0, right: 640, bottom: 63, toJSON: () => ({}),
  })
  const offsetH = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(220)
  try {
    populate()
    await mount()
    vi.useFakeTimers()

    await act(async () => { button('Show background activity').click() })
    const panel = document.getElementById('background-s1')!
    expect(panel.style.height).toBe('220px')

    await act(async () => { vi.advanceTimersByTime(350) })
    expect(panel.style.height).toBe('')
  } finally {
    vi.useRealTimers()
    offsetH.mockRestore()
    rect.mockRestore()
  }
})

test('categories are disjoint: a PTY is only a terminal — never a job dash, job count or Jobs row', async () => {
  populate()
  await mount()
  const groups = [...document.querySelectorAll('[data-dash-row] div[aria-label]')]
  expect(groups.map((g) => g.getAttribute('aria-label'))).toEqual(['2 subagents active', '1 jobs', '1 terminals', '1 reminders'])
  expect(groups[1]!.querySelector('[aria-label^="Job j2"]')).toBeNull()
  expect(groups[2]!.querySelector('[aria-label^="Terminal j2"]')).not.toBeNull()
  await click('Show background activity')
  const panel = document.getElementById('background-s1')!
  const jobsHeader = [...panel.querySelectorAll<HTMLButtonElement>('button[data-slot="collapsible-trigger"]')].find((b) => b.textContent?.startsWith('Jobs'))!
  expect(jobsHeader.textContent).toBe('Jobs1 running')
  await run(() => jobsHeader.click())
  const jobsBody = jobsHeader.parentElement!
  expect(jobsBody.textContent).toContain('mbx test -p tools')
  expect(jobsBody.textContent).not.toContain('python3 -q')
  // One row per category in the single panel: no category title twice across tiles and card headers.
  const names = [...panel.querySelectorAll('[data-tray-tiles] > *, button[data-slot="collapsible-trigger"]')].map((r) => r.textContent?.match(/^(To-do|Terminals|Subagents|Jobs|Kernels|Reminders|Artifacts|Browser|Whiteboard|Desktop|Code map)/)?.[0])
  expect(names.filter(Boolean)).toEqual([...new Set(names.filter(Boolean))])
  expect(names).toEqual(expect.arrayContaining(['Terminals', 'Subagents', 'Jobs', 'Reminders']))
})

test('jobRows keeps running non-PTY jobs only', async () => {
  const { jobRows } = await import('./BackgroundArea')
  expect(jobRows(jobs).map((j) => j.id)).toEqual(['j1'])
  expect(jobRows([{ ...jobs[0]!, state: 'finished' }])).toEqual([])
  expect(jobRows(undefined)).toEqual([])
})

test('every row of the panel — card headers, tiles and the rows inside cards — has the same vertical colour bar', async () => {
  populate()
  await mount()
  await click('Show background activity')
  const panel = document.getElementById('background-s1')!
  for (const h of [...panel.querySelectorAll<HTMLButtonElement>('button[data-slot="collapsible-trigger"]')]) {
    if (h.getAttribute('aria-expanded') === 'false') await run(() => h.click())
  }
  await run(() => undefined)
  // No horizontal dash or round dot stands in for a marker anywhere in the panel.
  expect(panel.querySelector('.activity-dash')).toBeNull()
  expect(panel.querySelector('.subagent-dot')).toBeNull()
  const marks = [...panel.querySelectorAll('[data-category-mark]')]
  // Headers: to-do, subagents, jobs, reminders; tile: terminals; rows: 2 subagents, 1 job, 1 reminder.
  expect(marks.length).toBeGreaterThanOrEqual(9)
  const shape = (m: Element) => m.className.split(' ').filter((c) => ['h-4', 'w-1', 'rounded-full'].includes(c)).sort()
  expect(marks.every((m) => shape(m).join() === 'h-4,rounded-full,w-1')).toBe(true)
  expect(marks.every((m) => !/\b(w-4|w-0\.5|w-\[11px\]|h-\[5px\]|size-2)\b/.test(m.className))).toBe(true)
  const tile = [...panel.querySelectorAll('[data-tray-tiles] > *')].find((t) => t.textContent?.startsWith('Terminals'))!
  expect(tile.querySelector('[data-category-mark]')!.className).toContain('border-foreground')
  const jobsHeader = [...panel.querySelectorAll('button[data-slot="collapsible-trigger"]')].find((b) => b.textContent?.startsWith('Jobs'))!
  expect(jobsHeader.querySelector('[data-category-mark]')!.className).toContain(backgroundColors.jobs.bg)
  const jobRow = panel.querySelector('[title="mbx test -p tools"]')!.parentElement!
  expect(jobRow.querySelector('[data-category-mark]')!.className).toContain(backgroundColors.jobs.bg)
})

test('the open grabber pill is a lighter gray, never the accent colour', async () => {
  const { readFileSync } = await import('node:fs')
  const css = readFileSync(new URL('../../styles.css', import.meta.url), 'utf8')
  const rule = css.slice(css.indexOf('[data-dash-row][data-open="true"] .tray-grabber-pill {'))
  const open = rule.slice(0, rule.indexOf('}'))
  expect(open).not.toMatch(/accent/)
  expect(open).toContain('background-color: color-mix(in oklab, var(--fg-tertiary) 22%, transparent)')
})

const replies = (n: number, from = 0) =>
  Array.from({ length: n }, (_, i) => ({ id: `a${from + i}`, kind: 'assistant' as const, text: `See [page ${from + i}](https://site${from + i}.example/p).`, open: false, turn: from + i }))
const setReplies = (entries: ReturnType<typeof replies>) =>
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, entries } } }))

test('links dash: none without links, exactly one for many; it opens the tray with Links expanded, the grabber with it folded', async () => {
  Element.prototype.scrollIntoView = vi.fn()
  useSessions.getState().ensure('s1')
  setReplies([{ id: 'a', kind: 'assistant', text: 'No links here, `https://code.example` is code.', open: false, turn: 1 }])
  await mount()
  // No links and nothing else: no bar at all.
  expect(document.querySelector('[data-links-dash]')).toBeNull()
  expect(document.querySelector('button')).toBeNull()
  await run(() => setReplies(replies(12)))
  const dashes = document.querySelectorAll('[data-links-dash]')
  expect(dashes).toHaveLength(1)
  expect(dashes[0]!.getAttribute('title')).toBe('12 links')
  expect(dashes[0]!.querySelectorAll('svg')).toHaveLength(1)
  expect(dashes[0]!.querySelector('svg')!.getAttribute('width')).toBe('24')
  expect(dashes[0]!.querySelector('svg')!.getAttribute('height')).toBe('5')
  // It sits after every other dash on the right: the outermost end.
  const right = document.querySelector('.tray-dash-right > div')!
  expect(right.lastElementChild).toBe(dashes[0])
  await run(() => (dashes[0] as HTMLButtonElement).click())
  expect(button('Links · 12').getAttribute('aria-expanded')).toBe('true')
  const rows = document.querySelectorAll('[data-links-card] ul[aria-label="Links"] > li')
  expect(rows).toHaveLength(12)
  // Newest first, with the host, and a filter past 8 links.
  expect(rows[0]!.textContent).toContain('page 11')
  expect(rows[0]!.textContent).toContain('site11.example')
  expect(document.querySelector('input[aria-label="Filter links"]')).not.toBeNull()
  await click('Hide background activity')
  await click('Show background activity')
  expect(button('Links · 12').getAttribute('aria-expanded')).toBe('false')
})

test('links dash pulses once when a new link lands, not for a re-render without one', async () => {
  useSessions.getState().ensure('s1')
  setReplies(replies(2))
  await mount()
  const svg = () => document.querySelector('[data-links-dash] svg')!
  expect(svg().classList.contains('link-dash-pulse')).toBe(false)
  await run(() => setReplies([...replies(2), { id: 'x', kind: 'assistant', text: 'still streaming https://new.example/pa', open: true, turn: 3 }]))
  expect(svg().classList.contains('link-dash-pulse')).toBe(false)
  await run(() => setReplies(replies(3)))
  expect(svg().classList.contains('link-dash-pulse')).toBe(true)
  expect(document.querySelector('[data-links-dash]')!.getAttribute('title')).toBe('3 links')
})

const docItem = (kind: SessionDoc['kind'], i: number, action: SessionDoc['action'] = 'edited', entryId?: string): SessionDoc => ({
  kind,
  id: `${kind}-${i}`,
  title: `${kind} title ${i}`,
  action,
  ...(entryId ? { entryId } : {}),
})

test('doc dashes: hidden at zero, one per populated kind in DOC_DASH_KINDS order after Links, click expands only that card, grabber folds them', async () => {
  Element.prototype.scrollIntoView = vi.fn()
  useSessions.getState().ensure('s1')
  docsMock.set(makeDocs())
  await mount()
  // Zero docs and nothing else: no doc dashes, no grabber.
  expect(document.querySelector('[data-docs-dashes]')).toBeNull()
  expect(document.querySelector('button')).toBeNull()

  // Populate links + all 5 doc kinds (multiple items per kind).
  await run(() => {
    setReplies(replies(2))
    docsMock.set(makeDocs({
      note: Array.from({ length: 10 }, (_, i) => docItem('note', i, i === 0 ? 'created' : 'edited', `e-note-${i}`)),
      board: [docItem('board', 1, 'edited', 'e-board-1'), docItem('board', 2, 'opened')],
      whiteboard: [docItem('whiteboard', 1, 'created', 'e-wb-1')],
      deck: [docItem('deck', 1, 'opened', 'e-deck-1'), docItem('deck', 2, 'created')],
      notebook: [docItem('notebook', 1, 'opened')],
    }))
  })

  // One category group immediately after the Links dash.
  const right = document.querySelector('.tray-dash-right > div')!
  const linksDash = document.querySelector('[data-links-dash]')!
  const docsGroup = document.querySelector('[data-docs-dashes]')!
  expect(linksDash.nextElementSibling).toBe(docsGroup)
  expect(right.lastElementChild).toBe(docsGroup)

  // Exactly 1 dash per kind regardless of count, in DOC_DASH_KINDS order, with approved styles.
  const docButtons = [...docsGroup.querySelectorAll<HTMLButtonElement>('[data-doc-dash]')]
  expect(docButtons.map((b) => b.getAttribute('data-doc-dash'))).toEqual([...DOC_DASH_KINDS])
  expect(docButtons.map((b) => b.getAttribute('title'))).toEqual(['10 notes', '2 boards', '1 whiteboard', '2 decks', '1 notebook'])
  for (const kind of DOC_DASH_KINDS) {
    const dash = docsGroup.querySelector(`[data-doc-dash="${kind}"] .activity-dash`)!
    expect(dash.className).toContain(backgroundColors[kind].bg)
    expect(dash.className.split(' ')).toEqual(expect.arrayContaining(['h-[5px]', 'w-4', 'rounded-full']))
  }

  // Click the Decks dash -> tray opens with ONLY Decks expanded, Links & other doc cards collapsed.
  await run(() => docsGroup.querySelector<HTMLButtonElement>('[data-doc-dash="deck"]')!.click())
  expect(button('Decks · 2').getAttribute('aria-expanded')).toBe('true')
  expect(button('Links · 2').getAttribute('aria-expanded')).toBe('false')
  expect(button('Notes · 10').getAttribute('aria-expanded')).toBe('false')
  expect(button('Boards · 2').getAttribute('aria-expanded')).toBe('false')
  expect(button('Whiteboards · 1').getAttribute('aria-expanded')).toBe('false')
  expect(button('Notebooks · 1').getAttribute('aria-expanded')).toBe('false')

  // Card order in tray: Links, then Notes, Boards, Whiteboards, Decks, Notebooks.
  const panel = document.getElementById('background-s1')!
  const cards = [...panel.querySelectorAll('[data-links-card], [data-doc-card]')]
  expect(cards.map((c) => c.getAttribute('data-doc-card') ?? 'links')).toEqual(['links', ...DOC_DASH_KINDS])

  // Click the Notes dash -> Notes expands and shows search filter (> 8 items).
  await run(() => docsGroup.querySelector<HTMLButtonElement>('[data-doc-dash="note"]')!.click())
  expect(button('Notes · 10').getAttribute('aria-expanded')).toBe('true')
  expect(document.querySelector('input[aria-label="Filter notes"]')).not.toBeNull()
  expect(document.querySelectorAll('[data-doc-card="note"] ul[aria-label="Notes"] > li')).toHaveLength(10)

  // Grabber closes and re-opens with all doc cards (and Links) folded closed.
  await click('Hide background activity')
  await click('Show background activity')
  expect(button('Links · 2').getAttribute('aria-expanded')).toBe('false')
  expect(button('Notes · 10').getAttribute('aria-expanded')).toBe('false')
  expect(button('Decks · 2').getAttribute('aria-expanded')).toBe('false')
})

test('doc dashes pulse once only for the kind whose count grew', async () => {
  useSessions.getState().ensure('s1')
  docsMock.set(makeDocs({
    note: [docItem('note', 1)],
    board: [docItem('board', 1)],
  }))
  await mount()
  const dash = (kind: SessionDoc['kind']) => document.querySelector(`[data-doc-dash="${kind}"] .activity-dash`)!
  expect(dash('note').classList.contains('dash-pulse')).toBe(false)
  expect(dash('board').classList.contains('dash-pulse')).toBe(false)

  // Grow notes only: notes pulses, boards does not.
  await run(() => docsMock.set(makeDocs({
    note: [docItem('note', 2), docItem('note', 1)],
    board: [docItem('board', 1)],
  })))
  expect(dash('note').classList.contains('dash-pulse')).toBe(true)
  expect(dash('board').classList.contains('dash-pulse')).toBe(false)
})

const observedMeta: ObservedMeta = {
  can_cancel: false,
  cost_rule: 'inside_parent',
  description: null,
  detail: null,
  external: 'ext-1',
  source: 'opencode_task',
  state: 'running',
  stop: null,
  tool_call: null,
}

test('subagent with no background activity renders Open parent link in Col 0 without a grabber button', async () => {
  sessionSummaries = [summary('p1', 'Parent chat'), summary('s1', 'Subagent chat', 'p1')]
  // Even before load_session populates `parent` on the store, the list_sessions fallback avoids a flash.
  await mount()
  const row = document.querySelector('[data-dash-row]')!
  expect(row).not.toBeNull()
  const link = row.children[0]?.querySelector<HTMLAnchorElement>('a[aria-label="Open parent: Parent chat"]')
  expect(link).not.toBeNull()
  expect(link?.getAttribute('href')).toBe('/c/p1')
  expect(link?.className).toContain('rounded-full')
  expect(link?.querySelector('.lucide-corner-left-up')).not.toBeNull()
  // Col 1 is an inert spacer, never a grabber button that could open an empty drawer.
  expect(row.children[1]?.tagName).toBe('DIV')
  expect(row.children[1]?.getAttribute('aria-hidden')).toBe('true')
  expect(document.querySelector('button')).toBeNull()
})

test('subagent with its own child subagents and jobs/terminals renders both Open parent circle and SubagentDashes alongside the grabber', async () => {
  sessionSummaries = [summary('p1', 'Parent chat'), summary('s1', 'Subagent chat', 'p1')]
  populate()
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, parent: 'p1' } } }))
  await mount()
  const row = document.querySelector('[data-dash-row]')!
  const col0 = row.children[0]!
  const parentLink = col0.querySelector<HTMLAnchorElement>('a[aria-label="Open parent: Parent chat"]')!
  const leftSide = col0.querySelector('.tray-dash-left')!
  const subagentGroup = leftSide.querySelector('div[aria-label="2 subagents active"]')!
  expect(parentLink).not.toBeNull()
  expect(parentLink.getAttribute('href')).toBe('/c/p1')
  expect(subagentGroup).not.toBeNull()
  // Parent circle sits to the outer-left of `.tray-dash-left` (not dimmed/shifted when the drawer opens).
  expect(leftSide.contains(parentLink)).toBe(false)
  expect(parentLink.compareDocumentPosition(leftSide) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  // Grabber in Col 1, jobs/terminals dashes in Col 2.
  const grabber = button('Show background activity')
  expect(row.children[1]).toBe(grabber)
  expect(row.children[2]?.querySelector('div[aria-label="1 jobs"]')).not.toBeNull()
  expect(row.children[2]?.querySelector('div[aria-label="1 terminals"]')).not.toBeNull()
  // No overflow clipping anywhere in the dash row.
  const cls = (el: Element) => (el.getAttribute('class') ?? '').split(/\s+/)
  for (const el of [row, ...row.querySelectorAll('*')]) {
    expect(cls(el).filter((c) => /^overflow-(x-)?(auto|scroll|hidden)$/.test(c))).toEqual([])
  }
})

test('subagent with trailing AdvisorPill and no activity renders both without a grabber button', async () => {
  sessionSummaries = [summary('p1', 'Parent chat'), summary('s1', 'Subagent chat', 'p1')]
  useSessions.getState().ensure('s1')
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, parent: 'p1' } } }))
  await mount(createElement(BackgroundArea, { session: 's1', trailing: createElement('span', null, 'Advisor idle') }))
  const row = document.querySelector('[data-dash-row]')!
  expect(row.children[0]?.querySelector('a[aria-label="Open parent: Parent chat"]')?.getAttribute('href')).toBe('/c/p1')
  expect(row.children[1]?.getAttribute('aria-hidden')).toBe('true')
  expect(row.children[2]?.textContent).toBe('Advisor idle')
  expect(document.querySelector('button')).toBeNull()
})

test('watch-only (observed) subagent does not duplicate Open parent in BackgroundArea', async () => {
  sessionSummaries = [summary('p1', 'Parent chat'), summary('s1', 'Observed child', 'p1', observedMeta)]
  useSessions.getState().ensure('s1')
  useSessions.setState((s) => ({ sessions: { ...s.sessions, s1: { ...s.sessions.s1!, parent: 'p1', observed: observedMeta } } }))
  await mount()
  expect(document.querySelector('[data-dash-row]')).toBeNull()
  expect(document.querySelector('a[aria-label^="Open parent:"]')).toBeNull()
  // Even with activity, observed subagents keep parent navigation in Header only.
  await run(() => populate())
  expect(button('Show background activity')).toBeDefined()
  expect(document.querySelector('a[aria-label^="Open parent:"]')).toBeNull()
})

test('outside-tap dismisses open tray while ignoring taps inside tray, dash row, and portaled Radix layers', async () => {
  populate()
  await mount()
  const outside = document.createElement('div')
  document.body.append(outside)
  await click('Show background activity')
  expect(useSessions.getState().sessions.s1?.todosShown).toBe(true)

  // Tapping inside the tray shell keeps it open.
  const panel = document.getElementById('background-s1')!
  const cardTrigger = panel.querySelector('button[data-slot="collapsible-trigger"]')!
  await run(() => cardTrigger.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true })))
  expect(useSessions.getState().sessions.s1?.todosShown).toBe(true)

  // Tapping inside portaled Radix poppers, sheets, sheet overlays, or dialogs does not prematurely close the tray.
  for (const attr of ['data-radix-popper-content-wrapper', 'data-slot="sheet-content"', 'data-slot="sheet-overlay"', 'data-slot="dialog-content"']) {
    const portal = document.createElement('div')
    const [k, v] = attr.split('=')
    portal.setAttribute(k!, v ? v.replace(/"/g, '') : '')
    const childBtn = document.createElement('button')
    portal.append(childBtn)
    document.body.append(portal)
    await run(() => childBtn.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true })))
    expect(useSessions.getState().sessions.s1?.todosShown).toBe(true)
    portal.remove()
  }

  // Tapping outside (e.g. transcript area) dismisses the tray.
  await run(() => outside.dispatchEvent(new MouseEvent('pointerdown', { bubbles: true })))
  expect(useSessions.getState().sessions.s1?.todosShown).toBe(false)
})

test('mobile touch hit-area expanders on grabber/dashes and 16px LinksCard search input prevent iOS zoom', async () => {
  Element.prototype.scrollIntoView = vi.fn()
  populate()
  setReplies(replies(10))
  await mount()
  const grabber = button('Show background activity')
  // A 44 px box (h-11, -my-2.5 keeps 24 px of layout), no longer a pseudo-element over a 24 px one.
  expect(grabber.className).toContain('h-11')
  const dash = document.querySelector<HTMLElement>('[data-links-dash]')!
  expect(dash.className).toContain('after:-inset-y-2.5')
  await run(() => dash.click())
  const search = document.querySelector<HTMLInputElement>('input[aria-label="Filter links"]')!
  expect(search.className).toContain('text-base')
  expect(search.className).toContain('md:text-xs')
  const jump = document.querySelector<HTMLButtonElement>('[data-links-card] button[title="Jump to message"]')!
  expect(jump.className).toContain('pointer-coarse:size-10')
  expect(jump.className).toContain('after:-inset-1.5')
})

test('238 P4: desk with live stream and 0 ordinary subagents hides Subagents card and dashes; child of a stream still renders', async () => {
  const streamChild = receiveComponent('method.agent.output.AgentInfo', {
    id: 'stream-1',
    parent: 's1',
    depth: 1,
    name: 's1',
    agent: null,
    model: 'claude-sonnet-4',
    kind: 'stream',
    state: { state: 'running' },
    started_at: new Date(Date.now() - 5_000).toISOString(),
    finished_at: null,
    last: '',
  })
  const st = useSessions.getState()
  st.ensure('s1')
  st.setChildren('s1', [streamChild])
  await mount()
  // 1 live stream + 0 ordinary subagents → no grabber, no Subagents card, no subagent dash.
  expect(document.querySelector('[data-dash-row]')).toBeNull()
  expect(document.querySelector('div[aria-label*="subagents"]')).toBeNull()

  // Adding a normal subagent spawned by the stream (`kind: 'chat'`, `parent: 'stream-1'`) DOES appear.
  const nestedSubagent = receiveComponent('method.agent.output.AgentInfo', {
    id: 'sub-of-stream',
    parent: 'stream-1',
    depth: 2,
    name: 'helper',
    agent: null,
    model: 'claude-sonnet-4',
    kind: 'chat',
    state: { state: 'running' },
    started_at: new Date(Date.now() - 3_000).toISOString(),
    finished_at: null,
    last: '',
  })
  await run(() => st.setChildren('s1', [streamChild, nestedSubagent]))
  expect(document.querySelector('div[aria-label="1 subagents active"]')).not.toBeNull()
  await click('Show background activity')
  expect(body()).toContain('Subagents')
  expect(body()).toContain('1 live')
  await click('Subagents')
  expect(body()).toContain('helper')
  expect(document.querySelector('a[href="/c/sub-of-stream"]')).not.toBeNull()
  expect(document.querySelector('a[href="/c/stream-1"]')).toBeNull()
})


// The engine's `waiting` (a reminder / job / terminal / child / reply keeps an idle subagent active): the dash stays, dimmer.
const WAIT = Date.UTC(2026, 11, 9, 12, 0, 0)
const waitingChild = (id: string, waiting_on: { kind: 'reminder' | 'job' | 'terminal' | 'child' | 'reply'; id: string; label: string; due_ms?: number }[], over: { parent?: string; depth?: number; activity?: 'running' | 'waiting' | 'idle'; state?: 'idle' | 'running' | 'cancelled'; beat?: number } = {}) => ({
  ...receiveComponent('method.agent.output.AgentInfo', {
    id, parent: over.parent ?? 's1', depth: over.depth ?? 1, name: id, agent: null, model: 'test-model', state: { state: over.state ?? 'idle' }, started_at: null, finished_at: null, last: '',
    activity: { state: { state: over.state ?? 'idle' }, activity: over.activity ?? 'waiting', waiting_on, last_active: null, turn_started_at: null, jobs: 0, ptys: 0, children: 0, asks: null, live: true },
  }),
  ...(over.beat === undefined ? {} : { beat: over.beat }),
})
const dash = (id: string) => document.querySelector<HTMLAnchorElement>(`a[href="/c/${id}"]`)
const dashClasses = (id: string) => dash(id)?.querySelector('.activity-dash')?.className.split(/\s+/) ?? []

test('a plain chat whose running child goes waiting keeps its dash: dimmer, no output blink, the tooltip naming the reminder', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
  vi.setSystemTime(WAIT)
  const st = useSessions.getState()
  st.ensure('s1')
  st.applyEvents([{ type: 'SubagentSpawned', parent: 's1', child: 'worker', name: 'worker', cap: null, agent: null, model: 'test-model' }])
  await mount()
  expect(dashClasses('worker')).not.toContain('subagent-dash-waiting')
  // The child's turn ends; with nothing else it would vanish. The engine says it waits on a timer.
  await run(() => st.applyEvents([
    { type: 'TurnFinished', session: 'worker', turn: 't', stop_reason: 'stop', usage: { prompt: 1, completion: 1, cached: 0 }, context: 1 },
  ]))
  expect(dash('worker')).toBeNull()
  await run(() => st.applyEvents([{ type: 'SessionActivityChanged', session: 'worker', activity: 'waiting', waiting_on: [{ kind: 'reminder', id: 'r1', label: 'check', due_ms: WAIT + 8 * 60_000 }] }]))
  expect(dashClasses('worker')).toEqual(expect.arrayContaining(['bg-project-malachite', 'h-[5px]', 'w-4', 'subagent-dash-waiting']))
  expect(dash('worker')?.getAttribute('title')).toBe('worker — waiting: reminder in 8 min · test-model')
  expect(dash('worker')?.getAttribute('aria-label')).toBe('worker — waiting: reminder in 8 min · test-model')
  expect(dash('worker')?.className).toContain('h-6')
  // The bar itself is up, so are the group's name and count.
  expect(document.querySelector('div[aria-label="1 subagents active"]')).not.toBeNull()
  expect(button('Show background activity')).toBeDefined()
  // The relative time follows the clock; past due reads "due now".
  await act(async () => { await vi.advanceTimersByTimeAsync(9 * 60_000); await tick() })
  expect(dash('worker')?.getAttribute('title')).toBe('worker — waiting: reminder due now · test-model')
  // Idle clears it at once.
  await run(() => st.applyEvents([{ type: 'SessionActivityChanged', session: 'worker', activity: 'idle', waiting_on: [] }]))
  expect(dash('worker')).toBeNull()
  expect(document.querySelector('[data-dash-row]')).toBeNull()
})

test('a waiting child alone raises the bar; the tooltips name a job and several items; the Subagents card says waiting', async () => {
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] })
  vi.setSystemTime(WAIT)
  useSessions.getState().setChildren('s1', [
    waitingChild('jobber', [{ kind: 'job', id: 'j123', label: '' }]),
    waitingChild('many', [{ kind: 'terminal', id: 't', label: '' }, { kind: 'reply', id: 'm', label: '' }, { kind: 'child', id: 'c', label: 'scout' }]),
  ])
  await mount()
  expect(dash('jobber')?.getAttribute('title')).toBe('jobber — waiting: job j123 running · test-model')
  expect(dash('many')?.getAttribute('title')).toBe('many — waiting: terminal open, reply +1 more · test-model')
  await click('Show background activity')
  await click('Subagents')
  expect(body()).toContain('2 live')
  expect(body()).toContain('waiting')
  expect(body()).not.toContain('running')
})

test('idle removes the dash; a stopped child (idle activity, stale waiting_on) is gone at once; an old-engine row reads idle', async () => {
  const st = useSessions.getState()
  const stopped = waitingChild('stopped', [{ kind: 'job', id: 'j1', label: '' }], { activity: 'idle', state: 'cancelled' })
  st.setChildren('s1', [waitingChild('waiter', [{ kind: 'terminal', id: 't', label: '' }]), stopped, waitingChild('idler', [], { activity: 'idle' }), receiveComponent('method.agent.output.AgentInfo', { id: 'old', parent: 's1', depth: 1, name: 'old', agent: null, model: 'm', state: { state: 'idle' }, started_at: null, finished_at: null, last: '' })])
  await mount()
  expect([...document.querySelectorAll('.subagent-dash-in')].map((a) => a.getAttribute('href'))).toEqual(['/c/waiter'])
  // The engine reports the waiter stopped: idle at once.
  await run(() => st.applyEvents([{ type: 'SessionActivityChanged', session: 'waiter', activity: 'idle', waiting_on: [] }]))
  expect(document.querySelector('.subagent-dash-in')).toBeNull()
  expect(document.querySelector('[data-dash-row]')).toBeNull()
})

test('running is unchanged: same malachite, width, height and output blink, none of the waiting style', async () => {
  const st = useSessions.getState()
  st.setChildren('s1', [{ ...child('runner'), beat: 7 }, waitingChild('sleeper', [{ kind: 'reply', id: 'm', label: '' }], { beat: 7 })])
  await mount()
  const runner = dashClasses('runner')
  expect(runner).toEqual(expect.arrayContaining(['activity-dash', 'subagent-dot', 'h-[5px]', 'w-4', 'bg-project-malachite', 'subagent-blink']))
  expect(runner).not.toContain('subagent-dash-waiting')
  expect(dash('runner')?.getAttribute('title')).toBe('runner · running · test-model')
  const sleeper = dashClasses('sleeper')
  expect(sleeper).toEqual(expect.arrayContaining(['activity-dash', 'h-[5px]', 'w-4', 'bg-project-malachite', 'subagent-dash-waiting']))
  expect(sleeper).not.toContain('subagent-blink')
  expect(dash('runner')?.className).toBe(dash('sleeper')?.className)
})

test('a nested waiting child counts: its own dash, with or without a waiting parent; an idle parent alone shows nothing', async () => {
  const st = useSessions.getState()
  st.setChildren('s1', [
    waitingChild('mid', [{ kind: 'child', id: 'leaf', label: 'leaf' }]),
    waitingChild('leaf', [{ kind: 'reminder', id: 'r', label: '', due_ms: Date.now() + 120_000 }], { parent: 'mid', depth: 2 }),
  ])
  await mount()
  expect(dash('mid')).not.toBeNull()
  expect(dash('leaf')).not.toBeNull()
  expect(document.querySelector('div[aria-label="2 subagents active"]')).not.toBeNull()
  // The parent is idle with nothing pending (the engine reports a `child` item while a descendant waits, but be robust to the order of updates): the grandchild's dash stays.
  await run(() => st.applyEvents([{ type: 'SessionActivityChanged', session: 'mid', activity: 'idle', waiting_on: [] }]))
  expect(dash('mid')).toBeNull()
  expect(dash('leaf')).not.toBeNull()
  expect(dash('leaf')?.getAttribute('title')).toMatch(/^leaf — waiting: reminder in \d+ (s|min) · test-model$/)
})
