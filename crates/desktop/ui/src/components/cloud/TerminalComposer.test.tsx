import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, type ReactElement } from 'react'
import { createRoot, type Root } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { TileHost } from '@/components/tiles/host'
import { InsideTileProvider } from '@/components/tiles/tile-context'
import { TooltipProvider } from '@/components/ui/tooltip'
import { NO_PICK, useDrafts } from '@/lib/drafts'
import { usePanes } from '@/lib/panes'
import type * as Popout from '@/lib/popout'
import type * as Rpc from '@/lib/rpc'
import type * as Discovery from '@/rpc/discovery'
import type { EntryInfo, SessionSummary } from '@/rpc/bindings/method.agent.output'
import { useConnection } from '@/store/connection'
import { useSessions } from '@/store/sessions'
import { terminalKey, useTerminalSessions } from '@/store/terminals'
import { NodeTerminal } from './NodeTerminal'
import { parse } from '@/lib/attach'
import {
  TERMINAL_COMPOSER_META,
  isSessionOnEngine,
  resolveShellCwd,
  sendTerminalMessage,
  sessionsForEngine,
  terminalComposerRef,
  withTerminalAttachment,
} from './terminal-composer-model'

const mocks = vi.hoisted(() => ({
  api: {} as Record<string, unknown>,
  navigate: vi.fn(),
  isPopout: vi.fn(() => false),
  openPopout: vi.fn(async (_t: Popout.PopoutTarget) => undefined),
  isTauri: vi.fn(() => false),
  emitTo: vi.fn(async (..._a: unknown[]) => undefined),
  mainShow: vi.fn(async () => undefined),
  mainFocus: vi.fn(async () => undefined),
  getByLabel: vi.fn(),
  capsAll: false,
}))

vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => mocks.api }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => mocks.navigate,
  useRouter: () => ({ history: { back: vi.fn() } }),
  useRouterState: () => '/terminal/xeus/main',
}))
vi.mock('@/rpc/discovery', async (original) => {
  const m = await original<typeof Discovery>()
  return { ...m, supports: (...a: Parameters<typeof m.supports>) => mocks.capsAll || m.supports(...a) }
})
vi.mock('@/lib/popout', async (original) => ({
  ...(await original<typeof Popout>()),
  isPopout: () => mocks.isPopout(),
  openPopout: (...a: Parameters<typeof Popout.openPopout>) => mocks.openPopout(...a),
  registerNodeTerminalPopout: vi.fn(),
}))
vi.mock('@/lib/tauri', () => ({
  isTauri: () => mocks.isTauri(),
}))
vi.mock('@tauri-apps/api/event', () => ({
  emitTo: (...a: unknown[]) => mocks.emitTo(...a),
}))
vi.mock('@tauri-apps/api/webviewWindow', () => ({
  WebviewWindow: {
    getByLabel: (...a: unknown[]) => mocks.getByLabel(...a),
  },
}))
vi.mock('@/components/chat/TerminalViewer', () => ({
  Terminal: () => h('div', { className: 'xterm', tabIndex: 0, 'data-testid': 'terminal-view' }),
  useNodeTerminalPoppedElsewhere: () => null,
}))
vi.mock('@/lib/owner', async (original) => ({
  ...(await original<object>()),
  useEngineLabel: (id: string) => (id === 'xeus' ? 'Xeus' : id === 'local-1' ? 'MacBook' : id),
}))

window.HTMLElement.prototype.scrollIntoView = () => {}
Element.prototype.setPointerCapture ??= () => {}

const sess = (id: string, over: Partial<SessionSummary> = {}): SessionSummary =>
  ({
    id,
    name: `name-${id}`,
    title: `Title ${id}`,
    project: null,
    archived: false,
    parent: null,
    desk: null,
    kind: 'chat',
    owner: 'xeus',
    here: false,
    running: false,
    updated_at: '2026-11-29T00:00:00Z',
    ...over,
  }) as SessionSummary

describe('terminal-composer-model pure helpers', () => {
  it('filters sessions to only unarchived root non-observed non-desk sessions on the terminal machine', () => {
    const all = [
      sess('on-xeus-old', { owner: 'xeus', here: false, updated_at: '2026-11-29T01:00:00Z' }),
      sess('on-xeus-new', { owner: 'xeus', here: false, updated_at: '2026-11-29T05:00:00Z' }),
      sess('on-other', { owner: 'atlas', here: false, updated_at: '2026-11-29T09:00:00Z' }),
      sess('on-local', { owner: 'local-1', here: true, updated_at: '2026-11-29T09:00:00Z' }),
      sess('archived', { owner: 'xeus', archived: true, updated_at: '2026-11-29T09:00:00Z' }),
      sess('child', { owner: 'xeus', parent: 'on-xeus-new', updated_at: '2026-11-29T09:00:00Z' }),
      sess('obs', { owner: 'xeus', kind: 'observed', updated_at: '2026-11-29T09:00:00Z' }),
      sess('desk', { owner: 'xeus', desk: 'chief', updated_at: '2026-11-29T09:00:00Z' }),
    ]
    expect(sessionsForEngine(all, 'xeus', 'local-1')).toEqual([
      { session: 'on-xeus-new', title: 'Title on-xeus-new' },
      { session: 'on-xeus-old', title: 'Title on-xeus-old' },
    ])
    expect(sessionsForEngine(all, 'local-1', 'local-1')).toEqual([{ session: 'on-local', title: 'Title on-local' }])
    expect(isSessionOnEngine({ owner: '', here: true }, 'local-1', 'local-1')).toBe(true)
    expect(isSessionOnEngine({ owner: '', here: true }, 'xeus', 'local-1')).toBe(false)
  })

  it('resolveShellCwd returns trimmed cwd and falls back silently to null on rejection or empty', async () => {
    expect(await resolveShellCwd(undefined)).toBeNull()
    expect(await resolveShellCwd(async () => '  /srv/app  ')).toBe('/srv/app')
    expect(await resolveShellCwd(async () => '   ')).toBeNull()
    expect(await resolveShellCwd(async () => null)).toBeNull()
    expect(
      await resolveShellCwd(async () => {
        throw new Error('method not found: shell_cwd')
      }),
    ).toBeNull()
  })

  it('withTerminalAttachment prepends a valid terminal marker, includes screen() guidance, and never duplicates', () => {
    const markerLine = `[attached terminal xeus:main "Build shell" · Xeus · ${TERMINAL_COMPOSER_META}]`
    const first = withTerminalAttachment("what's going on here?", {
      engine: 'xeus',
      shell: 'main',
      title: 'Build shell',
      node: 'Xeus',
      selfId: 'local-1',
    })
    expect(first).toBe(`${markerLine}\nwhat's going on here?`)
    expect(parse(first)).toEqual({
      refs: [
        {
          kind: 'terminal',
          id: 'xeus:main',
          title: 'Build shell',
          meta: `Xeus · ${TERMINAL_COMPOSER_META}`,
        },
      ],
      body: "what's going on here?",
    })

    // Node equal to title is not repeated; newlines and `]` are sanitized so the grammar round-trips.
    const sameTitle = terminalComposerRef({ engine: 'xeus', shell: 'main', title: 'Xeus', node: 'Xeus' })
    expect(sameTitle.meta).toBe(TERMINAL_COMPOSER_META)
    const dirty = withTerminalAttachment('hi', {
      engine: 'xeus',
      shell: 'term-1',
      title: 'Build\n"prod"',
      node: 'Xeus]box',
    })
    const parsedDirty = parse(dirty)
    expect(parsedDirty.refs).toHaveLength(1)
    expect(parsedDirty.refs[0]?.title).toBe('Build "prod"')
    expect(parsedDirty.refs[0]?.meta).not.toContain(']')
    expect(parsedDirty.body).toBe('hi')

    // Local / unqualified engine uses bare shell id and deduplicates across local/selfId spellings.
    const localBare = withTerminalAttachment('status?', {
      engine: 'local',
      shell: 'term-9',
      title: 'MacBook terminal',
      node: 'MacBook',
      selfId: 'local-1',
    })
    expect(parse(localBare).refs[0]?.id).toBe('term-9')
    const alreadySelf = `[attached terminal local-1:term-9 "MacBook terminal" · MacBook]\nstatus?`
    expect(
      withTerminalAttachment(alreadySelf, {
        engine: 'local',
        shell: 'term-9',
        title: 'MacBook terminal',
        node: 'MacBook',
        selfId: 'local-1',
      }),
    ).toBe(alreadySelf)
    expect(
      withTerminalAttachment(first, {
        engine: 'xeus',
        shell: 'main',
        title: 'Build shell',
        node: 'Xeus',
      }),
    ).toBe(first)

    // Preserves other attachments and still attaches when a different terminal is present.
    const withNoteAndOther = '[attached note n1 "Runbook"]\n[attached terminal atlas:sh-1 "Atlas"]\ncompare'
    const combined = withTerminalAttachment(withNoteAndOther, {
      engine: 'xeus',
      shell: 'main',
      title: 'Build shell',
      node: 'Xeus',
    })
    expect(parse(combined).refs.map((r) => `${r.kind}:${r.id}`)).toEqual([
      'terminal:xeus:main',
      'note:n1',
      'terminal:atlas:sh-1',
    ])
    expect(parse(combined).body).toBe('compare')
  })

  it('sendTerminalMessage creates on engine with shell cwd, falls back on old peer, handles harness, and sends to existing', async () => {
    const createSession = vi.fn(async () => 'new-s1')
    const sendInput = vi.fn(async () => 'new-s1')
    const steer = vi.fn(async () => null)

    const res1 = await sendTerminalMessage(
      {
        shellCwd: async () => '/home/sky/repo',
        createSession,
        sendInput,
        steer,
      },
      {
        engine: 'xeus',
        shell: 'main',
        title: 'Xeus',
        node: 'Xeus',
        session: null,
        running: false,
        text: 'check build',
        files: ['/tmp/a.png'],
        clientId: 'cid-1',
        pick: { model: 'openai/gpt-5.4', effort: 'high' },
      },
    )
    expect(res1).toEqual({ session: 'new-s1', created: true })
    expect(createSession).toHaveBeenCalledWith(
      expect.objectContaining({
        engine: 'xeus',
        cwd: '/home/sky/repo',
        model: 'openai/gpt-5.4',
        effort: 'high',
        retention: 'durable',
      }),
    )
    const expectedXeusMarker = `[attached terminal xeus:main "Xeus" · ${TERMINAL_COMPOSER_META}]`
    expect(sendInput).toHaveBeenCalledWith('new-s1', `${expectedXeusMarker}\ncheck build`, ['/tmp/a.png'], 'cid-1')

    // Old remote peer where shell_cwd throws: falls back silently to cwd: null (home)
    createSession.mockClear()
    sendInput.mockClear()
    await sendTerminalMessage(
      {
        shellCwd: async () => {
          throw new Error('Method not found')
        },
        createSession,
        sendInput,
        steer,
      },
      {
        engine: 'old-node',
        shell: 'main',
        title: 'old-node',
        session: null,
        running: false,
        text: 'hello',
        files: [],
        clientId: 'cid-2',
      },
    )
    expect(createSession).toHaveBeenCalledWith(expect.objectContaining({ engine: 'old-node', cwd: null }))
    expect(sendInput).toHaveBeenCalledWith(
      'new-s1',
      `[attached terminal old-node:main "old-node" · ${TERMINAL_COMPOSER_META}]\nhello`,
      [],
      'cid-2',
    )

    // Harness session passes harness and suppresses native model/effort in create_session
    createSession.mockClear()
    sendInput.mockClear()
    const setHarnessOption = vi.fn(async () => ({ options: [], pending: false }))
    await sendTerminalMessage(
      {
        shellCwd: async () => '/work/proj',
        createSession,
        harnessOptions: async () => [
          { id: 'model', name: 'Model', category: 'model', current: 'sonnet', options: [{ value: 'opus', name: 'Opus' }] } as never,
        ],
        setHarnessOption,
        sendInput,
        steer,
      },
      {
        engine: 'xeus',
        shell: 'main',
        title: 'Xeus',
        node: 'Xeus',
        session: null,
        running: false,
        text: 'fix tests',
        files: [],
        clientId: 'cid-3',
        harness: 'claude',
        pick: { model: 'opus', effort: null },
      },
    )
    expect(createSession).toHaveBeenCalledWith(
      expect.objectContaining({
        engine: 'xeus',
        cwd: '/work/proj',
        harness: 'claude',
        model: null,
        effort: null,
      }),
    )
    expect(setHarnessOption).toHaveBeenCalledWith('new-s1', 'model', 'opus')

    // Existing idle session: sendInput only, no createSession or shellCwd; always includes terminal marker.
    createSession.mockClear()
    sendInput.mockClear()
    const shellCwd = vi.fn(async () => '/unused')
    const resExisting = await sendTerminalMessage(
      { shellCwd, createSession, sendInput, steer },
      {
        engine: 'xeus',
        shell: 'main',
        title: 'Xeus',
        node: 'Xeus',
        session: 's-exist',
        running: false,
        text: 'follow up',
        files: [],
        clientId: 'cid-4',
      },
    )
    expect(resExisting).toEqual({ session: 's-exist', created: false })
    expect(shellCwd).not.toHaveBeenCalled()
    expect(createSession).not.toHaveBeenCalled()
    expect(sendInput).toHaveBeenCalledWith('s-exist', `${expectedXeusMarker}\nfollow up`, [], 'cid-4')

    // Existing running session: steer also includes terminal marker.
    steer.mockClear()
    await sendTerminalMessage(
      { shellCwd, createSession, sendInput, steer },
      {
        engine: 'xeus',
        shell: 'main',
        title: 'Xeus',
        node: 'Xeus',
        session: 's-exist',
        running: true,
        text: 'change course',
        files: [],
        clientId: 'cid-5',
      },
    )
    expect(steer).toHaveBeenCalledWith('s-exist', `${expectedXeusMarker}\nchange course`, 'cid-5', [])
  })
})

describe('NodeTerminal + TerminalComposer DOM integration', () => {
  let calls: unknown[][]
  let root: Root
  let el: HTMLDivElement
  let sessionsList: SessionSummary[]
  let acpEntries: EntryInfo[]
  let shellCwdAnswer: () => Promise<string | null>
  let terminalWatchAnswer: (...a: unknown[]) => unknown
  const origPanes = usePanes.getState()

  beforeEach(() => {
    vi.clearAllMocks()
    calls = []
    mocks.capsAll = true
    mocks.isPopout.mockReturnValue(false)
    mocks.isTauri.mockReturnValue(false)
    mocks.getByLabel.mockResolvedValue({ show: mocks.mainShow, setFocus: mocks.mainFocus })
    useTerminalSessions.getState().reset()
    sessionsList = [
      sess('s-xeus-1', { owner: 'xeus', title: 'Xeus Build', updated_at: '2026-11-29T05:00:00Z' }),
      sess('s-atlas-1', { owner: 'atlas', title: 'Atlas Unrelated', updated_at: '2026-11-29T08:00:00Z' }),
    ]
    acpEntries = [
      { key: 'claude', command: 'claude-agent-acp', description: 'Claude Code', status: 'ok', args: [], env: {}, skills_dir: null } as unknown as EntryInfo,
    ]
    shellCwdAnswer = async () => '/Users/sky/Develop/theuth'
    terminalWatchAnswer = () => null

    const answers: Record<string, (...a: unknown[]) => unknown> = {
      list_models: () => [
        { id: 'm/one', name: 'One', provider: 'm', context: 0, reasoning: true, image: true, efforts: ['low', 'high'], budget_min: null, budget_max: null, local: false },
      ],
      list_sessions: () => sessionsList,
      list_skills: () => [],
      vision_model: () => null,
      list_mcp: () => [],
      list_terminals: () => [],
      list_acp: () => acpEntries,
      engine_call: (_engine: unknown, method: unknown) => (method === 'list_acp' ? acpEntries : null),
      mesh_status: () => ({ self_id: 'local-1', self_name: 'MacBook', peers: [{ id: 'xeus', name: 'Xeus', reachable: true, path: 'lan', last_seen_ms: 0 }], stats: [] }),
      load_session: () => new Promise(() => {}),
      shell_cwd: () => shellCwdAnswer(),
      create_session: () => ({ session: 'new-term-session', retention: 'durable', root: 'new-term-session', lease_secret: null }),
      send_input: (s: unknown) => s ?? 'new-term-session',
      steer: () => null,
      engine_shell: () => ({ engine: 'xeus', shell: 'main' }),
      shell_close: () => null,
      terminal_watch: (...a: unknown[]) => terminalWatchAnswer(...a),
    }

    mocks.api = new Proxy(
      {},
      {
        get: (_, name: string) =>
          async (...a: unknown[]) => {
            calls.push([name, ...a])
            return answers[name]?.(...a) ?? null
          },
      },
    )

    useConnection.setState({
      state: 'open',
      client: { call: async () => null } as never,
      discovery: { ...useConnection.getState().discovery, phase: 'legacy' },
      info: { favorite_models: [], default_model: 'm/one' } as never,
    })
    useDrafts.setState({ pick: NO_PICK, by: {}, settings: {} })
    useSessions.setState({ sessions: {} })
    usePanes.setState({ ws: null, leaves: [], focused: null, selected: null })
  })

  afterEach(() => {
    act(() => root.unmount())
    el.remove()
    document.body.innerHTML = ''
    useTerminalSessions.getState().reset()
    usePanes.setState(origPanes)
  })

  async function mount(node: ReactElement) {
    el = document.createElement('div')
    document.body.append(el)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    root = createRoot(el)
    await act(async () =>
      root.render(h(QueryClientProvider, { client: qc }, h(TooltipProvider, null, node))),
    )
  }

  async function typeInComposer(text: string) {
    const ta = el.querySelector<HTMLTextAreaElement>('[data-terminal-composer] textarea')!
    expect(ta).not.toBeNull()
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(ta, text)
      ta.dispatchEvent(new Event('input', { bubbles: true }))
    })
  }

  const click = (target: Element | null) =>
    act(async () => {
      expect(target).not.toBeNull()
      ;(target as HTMLElement).click()
    })

  it('the expanded composer is a flex-column sibling below the terminal (the terminal shrinks and refits), never an absolute overlay on its rows', async () => {
    usePanes.setState({ ws: {} as never, leaves: ['tile:view::%2Fterminal%2Fxeus%2Fmain'], focused: null, selected: 'tile:view::%2Fterminal%2Fxeus%2Fmain' })
    await mount(
      h(
        TileHost.Provider,
        { value: 'tile:view::%2Fterminal%2Fxeus%2Fmain' },
        h(InsideTileProvider, { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) }),
      ),
    )
    const term = el.querySelector<HTMLElement>('[data-testid="terminal-view"]')!
    const dock = el.querySelector<HTMLElement>('[data-terminal-composer]')!
    expect(dock).not.toBeNull()
    // Same column as the terminal, after it: it takes its own height there.
    expect(dock.parentElement).toBe(term.parentElement)
    expect(term.compareDocumentPosition(dock) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(dock.parentElement!.className).toMatch(/\bflex\b/)
    expect(dock.parentElement!.className).toMatch(/\bflex-col\b/)
    const own = dock.className.split(/\s+/)
    expect(own).not.toContain('absolute')
    expect(own).not.toContain('wb-dock')
    expect(own).toContain('shrink-0')
    // Nothing that would float the composer over the terminal sits between the two.
    for (let n: HTMLElement | null = dock; n && n !== dock.parentElement; n = n.parentElement) {
      expect(n.className.split(/\s+/)).not.toContain('absolute')
    }
  })

  it('renders on a terminal tile, keeps focus off the composer on mount, collapses/expands, and opens a new session beside the tile with shell cwd', async () => {
    const placeSpy = vi.fn()
    usePanes.setState({
      ws: {} as never,
      leaves: ['tile:view::%2Fterminal%2Fxeus%2Fmain'],
      focused: null,
      selected: 'tile:view::%2Fterminal%2Fxeus%2Fmain',
      place: placeSpy,
    })

    await mount(
      h(
        TileHost.Provider,
        { value: 'tile:view::%2Fterminal%2Fxeus%2Fmain' },
        h(
          InsideTileProvider,
          { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
        ),
      ),
    )

    const dock = el.querySelector('[data-terminal-composer]')
    expect(dock).not.toBeNull()

    // Terminal keeps keyboard focus on mount — composer textarea must NOT steal focus.
    const ta = el.querySelector<HTMLTextAreaElement>('[data-terminal-composer] textarea')
    expect(ta).not.toBeNull()
    expect(document.activeElement).not.toBe(ta)

    // Collapsible so it doesn't eat terminal rows.
    await click(el.querySelector('button[aria-label="Collapse composer"]'))
    expect(el.querySelector('[data-terminal-composer]')).toBeNull()
    expect(el.querySelector('[data-terminal-composer-collapsed]')).not.toBeNull()
    const clearance = el.querySelector('[data-terminal-composer-clearance]')
    expect(clearance).not.toBeNull()
    expect(clearance?.className).toContain('h-[calc(28px+var(--safe-bottom,0px))]')

    await click(el.querySelector('button[aria-label="Expand composer"]'))
    expect(el.querySelector('[data-terminal-composer]')).not.toBeNull()
    expect(el.querySelector('[data-terminal-composer-clearance]')).toBeNull()

    // Send on "New session": resolves shell_cwd, creates session on xeus with cwd, opens pane beside tile.
    await typeInComposer('debug the failing test')
    await click(el.querySelector('[data-terminal-composer] button[aria-label="Send"]'))

    await vi.waitFor(() => expect(calls.some((c) => c[0] === 'send_input')).toBe(true))
    expect(calls.find((c) => c[0] === 'shell_cwd')).toEqual(['shell_cwd', 'main', 'xeus'])
    expect(calls.find((c) => c[0] === 'create_session')?.[1]).toMatchObject({
      engine: 'xeus',
      cwd: '/Users/sky/Develop/theuth',
      retention: 'durable',
    })
    expect(calls.find((c) => c[0] === 'send_input')).toEqual([
      'send_input',
      'new-term-session',
      `[attached terminal xeus:main "Xeus" · ${TERMINAL_COMPOSER_META}]\ndebug the failing test`,
      [],
      null,
      expect.any(String),
    ])
    expect(placeSpy).toHaveBeenCalledWith('tile:view::%2Fterminal%2Fxeus%2Fmain', 'new-term-session', 'right')
    expect(mocks.navigate).toHaveBeenCalledWith({ to: '/c/$session', params: { session: 'new-term-session' } })
  })

  it('renders on a terminal popout window and focuses the new session in the main window on Tauri', async () => {
    mocks.isPopout.mockReturnValue(true)
    mocks.isTauri.mockReturnValue(true)
    shellCwdAnswer = async () => '/srv/worker'

    await mount(h(NodeTerminal, { engine: 'xeus', shell: 'sh-2', name: 'Xeus' }))

    expect(el.querySelector('[data-terminal-composer]')).not.toBeNull()
    await typeInComposer('inspect logs')
    await click(el.querySelector('[data-terminal-composer] button[aria-label="Send"]'))

    await vi.waitFor(() => expect(mocks.emitTo).toHaveBeenCalledWith('main', 'navigate', '/c/new-term-session'))
    expect(mocks.mainShow).toHaveBeenCalledTimes(1)
    expect(mocks.mainFocus).toHaveBeenCalledTimes(1)
    expect(calls.find((c) => c[0] === 'create_session')?.[1]).toMatchObject({
      engine: 'xeus',
      cwd: '/srv/worker',
    })
  })

  it('session selector lists only sessions on that machine and sends to the picked existing session', async () => {
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )

    // Open session selector popover.
    await click(el.querySelector('button[aria-label="New session. Choose a session"]'))

    await vi.waitFor(() => {
      const list = document.querySelector('ul[aria-label="Sessions"]')
      expect(list?.textContent).toContain('Xeus Build')
    })
    const listText = document.querySelector('ul[aria-label="Sessions"]')?.textContent ?? ''
    expect(listText).toContain('Xeus Build')
    expect(listText).not.toContain('Atlas Unrelated')

    const existingBtn = Array.from(document.querySelectorAll('ul[aria-label="Sessions"] button')).find((b) =>
      b.textContent?.includes('Xeus Build'),
    )
    await click(existingBtn ?? null)

    await typeInComposer('run cargo check')
    await click(el.querySelector('[data-terminal-composer] button[aria-label="Send"]'))

    await vi.waitFor(() => expect(calls.some((c) => c[0] === 'send_input')).toBe(true))
    expect(calls.filter((c) => c[0] === 'create_session')).toHaveLength(0)
    expect(calls.filter((c) => c[0] === 'shell_cwd')).toHaveLength(0)
    expect(calls.find((c) => c[0] === 'send_input')).toEqual([
      'send_input',
      's-xeus-1',
      `[attached terminal xeus:main "Xeus" · ${TERMINAL_COMPOSER_META}]\nrun cargo check`,
      [],
      null,
      expect.any(String),
    ])

    // Sending a second message from the terminal composer must ALSO carry the terminal reference.
    await typeInComposer("what's going on here?")
    await click(el.querySelector('[data-terminal-composer] button[aria-label="Send"]'))
    await vi.waitFor(() => expect(calls.filter((c) => c[0] === 'send_input')).toHaveLength(2))
    expect(calls.filter((c) => c[0] === 'send_input')[1]).toEqual([
      'send_input',
      's-xeus-1',
      `[attached terminal xeus:main "Xeus" · ${TERMINAL_COMPOSER_META}]\nwhat's going on here?`,
      [],
      null,
      expect.any(String),
    ])
  })

  it('includes the harness picker for new sessions on the terminal machine and passes harness to create_session', async () => {
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )

    await vi.waitFor(() => expect(el.querySelector('button[aria-label="Harness: theuth"]')).not.toBeNull())

    // Simulate selecting the ACP harness (same store update HarnessBar.onSelect performs).
    await act(async () => {
      useDrafts.getState().setCreate({ harness: 'claude' })
    })
    expect(el.querySelector('button[aria-label="Harness: claude"]')).not.toBeNull()

    await typeInComposer('refactor module')
    await click(el.querySelector('[data-terminal-composer] button[aria-label="Send"]'))

    await vi.waitFor(() => expect(calls.some((c) => c[0] === 'create_session')).toBe(true))
    expect(calls.find((c) => c[0] === 'create_session')?.[1]).toMatchObject({
      engine: 'xeus',
      cwd: '/Users/sky/Develop/theuth',
      harness: 'claude',
      model: null,
      effort: null,
    })
  })

  it('remembers attached session and collapsed state across unmount/remount and isolates other terminals', async () => {
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )

    // Opening the session dropdown alone must NOT call terminal_watch.
    await click(el.querySelector('button[aria-label="New session. Choose a session"]'))
    await vi.waitFor(() => {
      expect(document.querySelector('ul[aria-label="Sessions"]')?.textContent).toContain('Xeus Build')
    })
    expect(calls.filter((c) => c[0] === 'terminal_watch')).toHaveLength(0)

    // Explicitly picking a session persists it and registers terminal_watch once.
    const existingBtn = Array.from(document.querySelectorAll('ul[aria-label="Sessions"] button')).find((b) =>
      b.textContent?.includes('Xeus Build'),
    )
    await click(existingBtn ?? null)
    expect(calls.filter((c) => c[0] === 'terminal_watch')).toEqual([
      ['terminal_watch', 'main', 's-xeus-1', 'xeus', true, 'xeus'],
    ])

    // Collapse composer too, then unmount.
    await click(el.querySelector('button[aria-label="Collapse composer"]'))
    expect(el.querySelector('[data-terminal-composer-collapsed]')).not.toBeNull()
    act(() => root.unmount())
    el.remove()

    // Remount the same terminal: collapsed pill remembers Xeus Build and re-registers terminal_watch.
    calls = []
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )
    await vi.waitFor(() => {
      expect(el.querySelector('[data-terminal-composer-collapsed]')?.textContent).toContain('Xeus Build')
    })
    expect(calls.filter((c) => c[0] === 'terminal_watch')).toEqual([
      ['terminal_watch', 'main', 's-xeus-1', 'xeus', true, 'xeus'],
    ])

    await click(el.querySelector('button[aria-label="Expand composer"]'))
    expect(el.querySelector('button[aria-label="Session: Xeus Build. Change session"]')).not.toBeNull()

    // A different shell on the same engine stays unattached and expanded.
    act(() => root.unmount())
    el.remove()
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'other-shell', name: 'Xeus' }) },
      ),
    )
    expect(el.querySelector('[data-terminal-composer]')).not.toBeNull()
    expect(el.querySelector('button[aria-label="New session. Choose a session"]')).not.toBeNull()
  })

  it('clears a persisted session when list_sessions shows it is deleted or archived', async () => {
    const key = terminalKey({ engine: 'xeus', shell: 'main' })
    useTerminalSessions.getState().setSession(key, 's-deleted')

    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )

    await vi.waitFor(() => {
      expect(useTerminalSessions.getState().byTerminal[key]).toBeUndefined()
      expect(el.querySelector('button[aria-label="New session. Choose a session"]')).not.toBeNull()
    })

    // Also clears an explicitly archived session.
    act(() => root.unmount())
    el.remove()
    sessionsList = [
      ...sessionsList,
      sess('s-archived', { owner: 'xeus', title: 'Old Session', archived: true }),
    ]
    useTerminalSessions.getState().setSession(key, 's-archived')

    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )

    await vi.waitFor(() => {
      expect(useTerminalSessions.getState().byTerminal[key]).toBeUndefined()
      expect(el.querySelector('button[aria-label="New session. Choose a session"]')).not.toBeNull()
    })
  })

  it('calls terminal_watch on new session send, skips when unsupported, and swallows RPC errors', async () => {
    // 1) New session created on send registers terminal_watch once.
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )
    await typeInComposer('run tests')
    await click(el.querySelector('[data-terminal-composer] button[aria-label="Send"]'))
    await vi.waitFor(() => expect(calls.some((c) => c[0] === 'terminal_watch')).toBe(true))
    expect(calls.filter((c) => c[0] === 'terminal_watch')).toEqual([
      ['terminal_watch', 'main', 'new-term-session', 'xeus', true, 'xeus'],
    ])
    expect(useTerminalSessions.getState().byTerminal[terminalKey({ engine: 'xeus', shell: 'main' })]?.session).toBe(
      'new-term-session',
    )

    // 2) Skips terminal_watch cleanly when unsupported by discovery.
    act(() => root.unmount())
    el.remove()
    calls = []
    mocks.capsAll = false
    useTerminalSessions.getState().reset()
    useConnection.setState({
      discovery: {
        ...useConnection.getState().discovery,
        phase: 'legacy',
        unavailable: new Set(['terminal_watch']),
      },
    })
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )
    await click(el.querySelector('button[aria-label="New session. Choose a session"]'))
    await vi.waitFor(() => {
      expect(document.querySelector('ul[aria-label="Sessions"]')?.textContent).toContain('Xeus Build')
    })
    const pickBtn = Array.from(document.querySelectorAll('ul[aria-label="Sessions"] button')).find((b) =>
      b.textContent?.includes('Xeus Build'),
    )
    await click(pickBtn ?? null)
    expect(calls.filter((c) => c[0] === 'terminal_watch')).toHaveLength(0)

    // 3) Swallows errors if terminal_watch rejects.
    act(() => root.unmount())
    el.remove()
    calls = []
    mocks.capsAll = true
    useConnection.setState({
      discovery: {
        ...useConnection.getState().discovery,
        phase: 'legacy',
        unavailable: new Set(),
      },
    })
    terminalWatchAnswer = () => Promise.reject(new Error('method not found'))
    useTerminalSessions.getState().setSession(terminalKey({ engine: 'xeus', shell: 'main' }), 's-xeus-1')
    await mount(
      h(
        InsideTileProvider,
        { children: h(NodeTerminal, { engine: 'xeus', shell: 'main', name: 'Xeus' }) },
      ),
    )
    await vi.waitFor(() => expect(calls.some((c) => c[0] === 'terminal_watch')).toBe(true))
    expect(useTerminalSessions.getState().byTerminal[terminalKey({ engine: 'xeus', shell: 'main' })]?.session).toBe(
      's-xeus-1',
    )
  })
})
