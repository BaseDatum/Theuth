import '../settings/test-dom'
import type * as Rpc from '@/lib/rpc'
import type * as Popout from '@/lib/popout'
import { canPopout, openPopout } from '@/lib/popout'
import { usePanes } from '@/lib/panes'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ComponentProps } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { SidebarProvider, useSidebar } from '@/components/ui/sidebar'
import { receiveComponent } from '@/rpc/bindings/receive'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import { useApprovals } from '@/store/approvals'
import { empty } from '@/store/reduce'
import { useSessions } from '@/store/sessions'
import { LOCAL, useEngines } from '@/link/engines'
import { queryKeys } from '@/lib/rpc'
import { useConnection } from '@/store/connection'
import { EngineChip, SessionItem } from './SessionItem'
import { formatRelativeLastActive } from './SessionMetaChips'

const navigate = vi.fn()
const select = vi.fn()
const rowClick = vi.fn()
const rowPointerDown = vi.fn()
const rowMouseDown = vi.fn()
vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
  Link: ({ to, params, ...props }: ComponentProps<'a'> & { to: string; params: Record<string, string> }) => createElement('a', { ...props, href: to.replace(/\$(\w+)/g, (_, key: string) => encodeURIComponent(params[key]!)) }),
}))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => ({}) }))
vi.mock('@/lib/meeting-link', () => ({ useMeetingForSession: () => null, openMeeting: vi.fn() }))
vi.mock('@/lib/popout', async (original) => ({ ...(await original<typeof Popout>()), canPopout: vi.fn(() => true), openPopout: vi.fn(async () => {}) }))
const mesh = vi.hoisted(() => ({ current: undefined as unknown }))
vi.mock('@/components/tasks/queries', async (original) => ({ ...(await original<object>()), useMesh: () => ({ data: mesh.current }) }))

const child = receiveComponent('method.agent.output.SessionSummary', { id: 'child', title: 'child', model: 'm', parent: 'root', running: true, created_at: '2026-11-16T12:00:00Z', updated_at: '2026-11-16T12:00:00Z' })
const glyph = (label: string) => document.querySelector(`[role="img"][aria-label="${label}"]`)!
let unmount = async () => {}
let client: QueryClient
async function mount(subagents: SessionSummary[] = [child], endless = false, pinned = false, at: { owner?: string; here?: boolean; meshId?: string | null; agent?: string | null } = {}) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient()
  await act(async () => root.render(createElement(QueryClientProvider, { client, children: createElement(SidebarProvider, null, createElement('div', { onClick: rowClick, onPointerDown: rowPointerDown, onMouseDown: rowMouseDown }, createElement(SessionItem, {
    id: 'root', title: 'Background work', created: '2026-11-16T12:00:00Z', tags: [], pinned, archived: false, project: null, owner: at.owner ?? '', epoch: 1, here: at.here ?? true, meshId: at.meshId, agent: at.agent, running: true, endless, subagents, active: false, selected: false, selecting: false, select,
  }))) })))
  unmount = async () => { await act(async () => root.unmount()) }
}
beforeEach(() => {
  vi.clearAllMocks()
  vi.mocked(canPopout).mockReturnValue(true)
  mesh.current = undefined
  useEngines.setState({ active: LOCAL, engines: [] })
  usePanes.setState({ focused: null, drag: null })
  useSessions.setState({ sessions: {
    root: { ...empty('root'), activity: 'thinking', running: true, jobs: new Set(['j1', 'j2']), ptys: new Set(['pty1']), reminders: new Set(['r1']) },
    child: { ...empty('child'), running: true },
  } })
  useApprovals.getState().replace([])
})
afterEach(async () => {
  await unmount()
  client?.clear()
  document.body.innerHTML = ''
})

test('every pulsing sidebar glyph is malachite; still glyphs keep their category colour; thinking stays info', async () => {
  await mount()
  expect(glyph('2 background jobs').getAttribute('class')).toContain('lucide-cog')
  expect(glyph('2 background jobs').getAttribute('class')).toContain('text-success')
  expect(glyph('2 background jobs').getAttribute('class')).toContain('animate-pulse')
  expect(glyph('Terminal running').getAttribute('class')).toContain('text-success')
  expect(glyph('Terminal running').getAttribute('class')).toContain('pty-live')
  expect(glyph('Terminal running').querySelector('.pty-cursor')).not.toBeNull()
  expect(glyph('1 reminder pending').getAttribute('class')).toContain('lucide-timer')
  expect(glyph('1 reminder pending').getAttribute('class')).toContain('text-project-plum')
  expect(glyph('1 reminder pending').getAttribute('class')).not.toContain('animate-pulse')
  expect(glyph('1 subagent running').getAttribute('class')).toContain('lucide-network')
  expect(glyph('1 subagent running').getAttribute('class')).toContain('text-success')
  expect(glyph('1 subagent running').getAttribute('class')).toContain('animate-pulse')
  expect(glyph('Thinking').getAttribute('class')).toContain('text-info')
})

test('an open but quiet terminal keeps a still terminal glyph labelled idle; a changing screen animates it; exit removes it', async () => {
  useSessions.setState({ sessions: { root: { ...empty('root'), terminals: new Set(['t1']) }, child: empty('child') } })
  await mount()
  const idle = glyph('Terminal idle')
  expect(idle.getAttribute('class')).toContain('text-project-faience')
  expect(idle.getAttribute('class')).not.toContain('pty-live')
  expect(idle.querySelector('title')?.textContent).toBe('Terminal idle')
  await act(async () => useSessions.getState().applyEvents([{ type: 'JobStarted', session: 'root', id: 't2', command: 'top', kind: 'pty', call_id: 'c2', log: '/l', name: null, pty: true }]))
  expect(glyph('2 terminals, 1 running').getAttribute('class')).toContain('pty-live')
  await act(async () => useSessions.getState().applyEvents([{ type: 'JobIdle', session: 'root', id: 't2', command: 'top', name: null, nudge: 1, quiet_secs: 1, secs: 1, user_typed_secs: null, why: '', output: '' }]))
  expect(glyph('2 terminals idle').getAttribute('class')).not.toContain('pty-live')
  await act(async () => useSessions.getState().applyEvents([
    { type: 'JobFinished', session: 'root', id: 't1', command: 'top', kind: 'pty', exit: 'killed', secs: 1, output: '', inline: false, pty: true },
    { type: 'JobFinished', session: 'root', id: 't2', command: 'top', kind: 'pty', exit: 'killed', secs: 1, output: '', inline: false, pty: true },
  ]))
  expect(document.querySelector('.lucide-square-terminal')).toBeNull()
})

test("a child's quiet terminal puts no terminal glyph on the root row", async () => {
  useSessions.setState({ sessions: { root: empty('root'), child: { ...empty('child'), terminals: new Set(['t1']) } } })
  await mount()
  expect(document.querySelector('.lucide-square-terminal')).toBeNull()
})

test('only an approval in this subtree turns the network glyph warning and stills it; resolving restores the malachite pulse', async () => {
  await mount()
  await act(async () => useApprovals.getState().add({ type: 'ApprovalRequested', id: 'other', session: 'unrelated', tool: 'shell', args: {}, risk: 'mutating', human_only: false }))
  expect(glyph('1 subagent running').getAttribute('class')).toContain('text-success')
  await act(async () => useApprovals.getState().add({ type: 'ApprovalRequested', id: 'approval', session: 'child', tool: 'shell', args: {}, risk: 'mutating', human_only: false }))
  expect(glyph('1 subagent running').getAttribute('class')).toContain('text-warning')
  expect(glyph('1 subagent running').getAttribute('class')).not.toContain('animate-pulse')
  await act(async () => useApprovals.getState().resolve('approval'))
  expect(glyph('1 subagent running').getAttribute('class')).toContain('text-success')
  expect(glyph('1 subagent running').getAttribute('class')).toContain('animate-pulse')
})

test('watch-only subagents use warning for requires_action, including live updates', async () => {
  const observed = receiveComponent('method.agent.output.ObservedMeta', { source: 'omp_task', external: 'child', state: 'requires_action', can_cancel: false, cost_rule: 'counted', detail: null })
  await mount([{ ...child, kind: 'observed', observed }])
  expect(glyph('1 subagent running').getAttribute('class')).toContain('text-warning')
  await act(async () => useSessions.setState((s) => ({ sessions: { ...s.sessions, child: { ...s.sessions.child!, observed: { ...observed, state: 'running' } } } })))
  expect(glyph('1 subagent running').getAttribute('class')).toContain('text-success')
})

test('a session hover action opens its chat without row selection, navigation or drag', async () => {
  await mount()
  const button = document.querySelector<HTMLButtonElement>('button[aria-label="Open in new window"]')!
  expect(button.title).toBe('Open in new window')
  expect(button.querySelector('.lucide-app-window')).not.toBeNull()
  expect(button.closest('a')).toBeNull()
  await act(async () => {
    button.dispatchEvent(Object.assign(new MouseEvent('pointerdown', { bubbles: true, button: 0, clientX: 10 }), { pointerId: 1, pointerType: 'mouse' }))
    button.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }))
    button.dispatchEvent(Object.assign(new MouseEvent('pointermove', { bubbles: true, clientX: 60 }), { pointerId: 1, pointerType: 'mouse' }))
    button.click()
  })
  expect(openPopout).toHaveBeenCalledExactlyOnceWith({ kind: 'chat', session: 'root' })
  expect(rowClick).not.toHaveBeenCalled()
  expect(rowPointerDown).not.toHaveBeenCalled()
  expect(rowMouseDown).not.toHaveBeenCalled()
  expect(select).not.toHaveBeenCalled()
  expect(navigate).not.toHaveBeenCalled()
  expect(usePanes.getState().drag).toBeNull()
})

test('no session hover action where second windows are unavailable', async () => {
  vi.mocked(canPopout).mockReturnValue(false)
  await mount()
  expect(document.querySelector('button[aria-label="Open in new window"]')).toBeNull()
})

test('the existing chat options menu retains Open in new window', async () => {
  await mount()
  const options = document.querySelector<HTMLButtonElement>('button[aria-label="Chat options"]')!
  await act(async () => options.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })))
  const item = [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((el) => el.textContent === 'Open in new window')!
  expect(item).toBeDefined()
  await act(async () => item.click())
  expect(openPopout).toHaveBeenCalledWith({ kind: 'chat', session: 'root' })
})

test('a one-line fractal context session shows the ∞ badge labelled Fractal context after its title', async () => {
  useSessions.setState({ sessions: {} })
  await mountItem({ pinned: false, active: false, running: false, endless: true, memory: 'endless' })
  expect(glyph('Fractal context').textContent).toBe('∞')
  expect(document.querySelector('[aria-label*="ndless"], [aria-label*="emory"]')).toBeNull()
})

test('a pinned chat shows a muted pin leftmost in its row, before the title; an unpinned one shows none', async () => {
  await mount([child], false, true)
  const link = document.querySelector('a[href="/c/root"]')!
  const pin = glyph('Pinned')
  expect(pin.querySelector('.lucide-pin')).not.toBeNull()
  expect(pin.className).toContain('text-fg-tertiary/70')
  const line1 = link.querySelector('[data-session-line="1"]') ?? link
  expect(line1.firstElementChild).toBe(pin)
  await unmount()
  document.body.innerHTML = ''
  await mount()
  expect(document.querySelector('[aria-label="Pinned"]')).toBeNull()
})

const peer = (id: string, name: string) => ({ id, name, reachable: true, last_seen_ms: 0, path: 'lan' })
const badge = () => document.querySelector<HTMLElement>('span[title^="runs on"]')?.textContent ?? null

test('a lone engine labels no row with its machine', async () => {
  mesh.current = { self_id: 'hub', self_name: '333', peers: [], stats: [] }
  await mount()
  expect(badge()).toBeNull()
})

test.each([
  [{ here: true }, '333'],
  [{ owner: 'p50', here: false }, 'P50'],
  [{ owner: 'gone', here: false }, null],
])('a 3-machine mesh labels every row with its machine, the hub too (%o → %s)', async (at, name) => {
  mesh.current = { self_id: 'hub', self_name: '333', peers: [peer('p50', 'P50'), peer('xeus', 'xeus')], stats: [] }
  await mount([child], false, false, at)
  expect(badge()).toBe(name)
})

const meshBadge = () => document.querySelector<HTMLElement>('[data-mesh-chip]')?.textContent ?? null

test('Shape A: on LOCAL, a session with meshId displays its paired mesh badge; hidden outside LOCAL or when meshId is null', async () => {
  useEngines.setState({
    active: LOCAL,
    engines: [
      { id: 'm1', name: 'Work Hub', kind: 'mesh', meshName: 'Work', relayHost: 'r.test', secure: true, pairedAt: 1, lastSeen: 1, order: 0 },
      { id: 'm2', name: 'Home Hub', kind: 'mesh', relayHost: 'r.test', secure: true, pairedAt: 1, lastSeen: 1, order: 1 },
    ],
  })
  await mount([child], false, false, { meshId: 'm1' })
  expect(meshBadge()).toBe('Work')
  await unmount()
  document.body.innerHTML = ''

  // Falls back to engine name when meshName is absent.
  await mount([child], false, false, { meshId: 'm2' })
  expect(meshBadge()).toBe('Home Hub')
  await unmount()
  document.body.innerHTML = ''

  // Device-only chat (`meshId: null`) shows no mesh badge.
  await mount([child], false, false, { meshId: null })
  expect(meshBadge()).toBeNull()
  await unmount()
  document.body.innerHTML = ''

  // Viewing a remote mesh directly (`active !== LOCAL`) shows no mesh badge.
  useEngines.setState({ active: 'm1' })
  await mount([child], false, false, { meshId: 'm1' })
  expect(meshBadge()).toBeNull()
})

test('top-level external harness session row shows its HarnessGlyph; native row does not', async () => {
  await mount([], false, false, { agent: 'antigravity' })
  const badge = glyph('antigravity')
  expect(badge).not.toBeNull()
  expect(badge.querySelector('svg')).not.toBeNull()
  await unmount()
  document.body.innerHTML = ''
  await mount([], false, false, { agent: null })
  expect(glyph('theuth')).toBeNull()
  expect(glyph('antigravity')).toBeNull()
})

test('on phone (isMobile): hides session popout button while keeping the Chat options menu', async () => {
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
    await mount()
    expect(document.querySelector('button[aria-label="Open in new window"]')).toBeNull()
    expect(document.querySelector('button[aria-label="Open in new pane"]')).toBeNull()
    expect(document.querySelector('button[aria-label="Chat options"]')).not.toBeNull()
  } finally {
    window.matchMedia = prevMatchMedia
  }
})

test('on phone (isMobile): tapping a chat row focuses it in panes and closes the mobile sheet even when another pane was focused', async () => {
  const prevMatchMedia = window.matchMedia
  window.matchMedia = ((query: string) => ({
    matches: query.includes('max-width: 767px') || query.includes('pointer: coarse'),
    media: query,
    onchange: null,
    addEventListener() {},
    removeEventListener() {},
    addListener() {},
    removeListener() {},
    dispatchEvent: () => false,
  })) as typeof window.matchMedia
  usePanes.setState({ ws: null, leaves: ['other', 'root'], focused: 'other', selected: 'other' })
  let controls: ReturnType<typeof useSidebar> | null = null
  function Capture() {
    controls = useSidebar()
    return null
  }
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient()
  try {
    await act(async () =>
      root.render(
        createElement(
          QueryClientProvider,
          { client },
          createElement(
            SidebarProvider,
            null,
            createElement(Capture),
            createElement(SessionItem, {
              id: 'root',
              title: 'Target chat',
              created: '2026-11-16T12:00:00Z',
              tags: [],
              pinned: false,
              archived: false,
              project: null,
              owner: '',
              epoch: 1,
              here: true,
              running: false,
              endless: false,
              subagents: undefined,
              active: true,
              selected: false,
              selecting: false,
              select,
            }),
          ),
        ),
      ),
    )
    await act(async () => controls!.setOpenMobile(true))
    expect(controls!.openMobile).toBe(true)
    const link = host.querySelector<HTMLAnchorElement>('a[href="/c/root"]')!
    await act(async () => {
      link.addEventListener('click', (e) => e.preventDefault(), { once: true })
      link.click()
    })
    expect(controls!.openMobile).toBe(false)
    expect(usePanes.getState().focused).toBe('root')
    expect(usePanes.getState().selected).toBe('root')
  } finally {
    await act(async () => root.unmount())
    host.remove()
    window.matchMedia = prevMatchMedia
  }
})

test.each([
  ['this engine (self_id)', 'hub', 'record on 333'],
  ['a peer', 'p50', 'record on P50'],
])('the sidebar engine chip hover names the record engine by name when it is %s', async (_where, home, text) => {
  mesh.current = { self_id: 'hub', self_name: '333', peers: [peer('p50', 'P50'), peer('xeus', 'xeus')], stats: [] }
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient()
  await act(async () => root.render(createElement(QueryClientProvider, { client: qc }, createElement(EngineChip, { owner: 'xeus', epoch: 2, home }))))
  expect(host.querySelector('span')?.getAttribute('title')).toContain(text)
  await act(async () => root.unmount())
})

async function mountItem(
  overrides: Partial<ComponentProps<typeof SessionItem>> = {},
  opts: { styles?: { name: string; icon: string | null; color: string | null }[]; defaultModel?: string } = {},
) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  client = new QueryClient()
  if (opts.styles) client.setQueryData(queryKeys.projectStyles, opts.styles)
  useConnection.setState({ info: opts.defaultModel ? ({ default_model: opts.defaultModel } as never) : null })
  await act(async () =>
    root.render(
      createElement(
        QueryClientProvider,
        { client },
        createElement(
          SidebarProvider,
          null,
          createElement(SessionItem, {
            id: 's-meta',
            title: 'Metadata session',
            created: '2026-12-15T12:00:00Z',
            updatedAt: '2026-12-15T13:51:00Z',
            finishedAt: '2026-12-15T13:51:00Z',
            tags: [],
            pinned: false,
            archived: false,
            project: 'orion',
            owner: '',
            epoch: 1,
            here: true,
            running: false,
            endless: false,
            memory: 'epochs',
            model: 'anthropic/claude-opus-4-1',
            subagents: undefined,
            active: false,
            openInPane: false,
            selected: false,
            selecting: false,
            select,
            ...overrides,
          }),
        ),
      ),
    ),
  )
  unmount = async () => {
    await act(async () => root.unmount())
  }
  return host
}

test('pinned and active rows render the chip row, and an inactive unpinned row does not', async () => {
  useSessions.setState({ sessions: {} })

  // Inactive unpinned row stays one line (no chip row).
  await mountItem({ pinned: false, active: false, openInPane: false, running: false })
  expect(document.querySelector('[data-session-chips]')).toBeNull()
  await unmount()
  document.body.innerHTML = ''

  // Pinned row renders the chip row.
  await mountItem({ pinned: true, active: false, running: false })
  expect(document.querySelector('[data-session-chips]')).not.toBeNull()
  await unmount()
  document.body.innerHTML = ''

  // Active route row renders the chip row.
  await mountItem({ pinned: false, active: true, running: false })
  expect(document.querySelector('[data-session-chips]')).not.toBeNull()
  await unmount()
  document.body.innerHTML = ''

  // Session open in another split pane renders the chip row.
  await mountItem({ pinned: false, active: false, openInPane: true, running: false })
  expect(document.querySelector('[data-session-chips]')).not.toBeNull()
  await unmount()
  document.body.innerHTML = ''

  // Session running a turn right now renders the chip row.
  await mountItem({ pinned: false, active: false, running: true })
  expect(document.querySelector('[data-session-chips]')).not.toBeNull()
  await unmount()
  document.body.innerHTML = ''

  // Session listed under Active (e.g. lingering or holding background work) renders the chip row.
  await mountItem({ pinned: false, active: false, openInPane: false, running: false, inActiveSection: true })
  expect(document.querySelector('[data-session-chips]')).not.toBeNull()
})

test('the chip row shows project (with icon and colour), context mode, last active and non-default model or agent', async () => {
  vi.useFakeTimers()
  vi.setSystemTime(new Date('2026-12-15T13:54:00Z'))
  useSessions.setState({ sessions: {} })
  try {
    await mountItem(
      {
        pinned: true,
        project: 'orion',
        memory: 'endless',
        endless: true,
        finishedAt: '2026-12-15T13:51:00Z',
        model: 'openai/gpt-5-mini',
      },
      {
        styles: [{ name: 'orion', icon: 'Rocket', color: 'lapis' }],
        defaultModel: 'anthropic/claude-opus-4-1',
      },
    )
    const projectChip = document.querySelector<HTMLElement>('[data-chip="project"]')!
    expect(projectChip.textContent).toBe('orion')
    expect(projectChip.querySelector('.lucide-rocket')).not.toBeNull()
    expect(projectChip.querySelector('svg')?.getAttribute('class')).toContain('text-project-lapis')
    expect(document.querySelector('[data-chip="context"]')?.textContent).toBe('Fractal')
    expect(document.querySelector('[data-chip="last-active"]')?.textContent).toBe('3m')
    expect(document.querySelector('[data-chip="runtime"]')?.textContent).toBe('gpt-5-mini')

    // Matching the default model hides the runtime chip.
    await unmount()
    document.body.innerHTML = ''
    await mountItem(
      {
        pinned: true,
        project: 'orion',
        memory: 'log',
        log: true,
        finishedAt: '2026-12-15T11:54:00Z',
        model: 'anthropic/claude-opus-4-1',
      },
      { defaultModel: 'anthropic/claude-opus-4-1' },
    )
    expect(document.querySelector('[data-chip="context"]')?.textContent).toBe('Log')
    expect(document.querySelector('[data-chip="last-active"]')?.textContent).toBe('2h')
    expect(document.querySelector('[data-chip="runtime"]')).toBeNull()

    // External harness shows its agent name on the runtime chip.
    await unmount()
    document.body.innerHTML = ''
    await mountItem({ pinned: true, agent: 'codex', harnessModel: 'gpt-5-codex', finishedAt: '2026-12-14T10:00:00Z' })
    expect(document.querySelector('[data-chip="runtime"]')?.textContent).toBe('codex')
    expect(formatRelativeLastActive('2026-12-14T10:00:00Z', Date.parse('2026-12-15T13:54:00Z'))).toBe('Mon')
  } finally {
    vi.useRealTimers()
  }
})

test('no project chip is rendered when the session has no project', async () => {
  useSessions.setState({ sessions: {} })
  await mountItem({ pinned: true, project: null, memory: 'epochs' })
  expect(document.querySelector('[data-session-chips]')).not.toBeNull()
  expect(document.querySelector('[data-chip="project"]')).toBeNull()
  expect(document.querySelector('[data-chip="context"]')?.textContent).toBe('Epochs')
})

test('two-row rows drop the line-1 context-mode marker while one-line rows keep it', async () => {
  useSessions.setState({ sessions: {} })

  // One-line Fractal row keeps ∞ on line 1.
  await mountItem({ pinned: false, active: false, running: false, endless: true, memory: 'endless' })
  expect(document.querySelector('[data-session-chips]')).toBeNull()
  expect(glyph('Fractal context').textContent).toBe('∞')
  await unmount()
  document.body.innerHTML = ''

  // One-line Log row keeps `log` on line 1.
  await mountItem({ pinned: false, active: false, running: false, log: true, memory: 'log' })
  expect(document.querySelector('[data-session-chips]')).toBeNull()
  expect(glyph('Log context').textContent).toBe('log')
  await unmount()
  document.body.innerHTML = ''

  // Two-row Fractal row drops ∞ from line 1 and shows Fractal chip on line 2.
  await mountItem({ pinned: true, endless: true, memory: 'endless' })
  expect(document.querySelector('[data-chip="context"]')?.textContent).toBe('Fractal')
  expect(document.querySelector('[aria-label="Fractal context"]')).toBeNull()
  await unmount()
  document.body.innerHTML = ''

  // Two-row Log row drops `log` from line 1 and shows Log chip on line 2.
  await mountItem({ pinned: true, log: true, memory: 'log' })
  expect(document.querySelector('[data-chip="context"]')?.textContent).toBe('Log')
  expect(document.querySelector('[aria-label="Log context"]')).toBeNull()
})

test('SessionItem row wrapper and machine/mesh chips constrain horizontal overflow', async () => {
  useEngines.setState({
    active: LOCAL,
    engines: [{ id: 'mesh-1', kind: 'mesh', name: 'A Very Long Paired Mesh Name That Could Overflow', pairedAt: 1 } as never],
  })
  await mount([], false, false, { meshId: 'mesh-1' })
  const wrapper = document.querySelector<HTMLElement>('.group\\/menu-item')!
  expect(wrapper.className.split(/\s+/)).toEqual(expect.arrayContaining(['min-w-0', 'overflow-x-clip']))
  const chip = document.querySelector<HTMLElement>('[data-mesh-chip]')!
  expect(chip.className.split(/\s+/)).toEqual(expect.arrayContaining(['max-w-28', 'min-w-0']))
  expect(chip.querySelector('span')?.className.split(/\s+/)).toContain('truncate')
})
