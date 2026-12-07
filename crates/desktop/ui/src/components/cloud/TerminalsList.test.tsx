import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { TerminalInfo } from '@/rpc/bindings/method.agent.output'
import { terminalPath, useUserTerminals } from '@/store/terminals'

const mocks = vi.hoisted(() => ({
  terminalsList: vi.fn(),
  shellClose: vi.fn(),
  openTerminalPane: vi.fn(),
  navigate: vi.fn(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<object>()),
  useNavigate: () => mocks.navigate,
}))
vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({ terminals_list: mocks.terminalsList, shell_close: mocks.shellClose, engine_shell: vi.fn() }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: undefined }) }))
vi.mock('@/components/nav/SectionBand', () => ({ SectionBand: () => null }))
vi.mock('@/components/nav/SectionRow', () => ({ SectionRow: (p: { children: unknown }) => h('div', null, p.children as never) }))
vi.mock('@/components/chat/Panes', () => ({ useCreateDrag: () => ({}), useViewDrag: () => ({}) }))
vi.mock('@/lib/popout', () => ({ POPOUT: false, isPopout: () => false, canPopout: () => false, openPopout: vi.fn() }))
vi.mock('@/components/sidebar/CreateTerminal', async (original) => ({
  ...(await original<typeof import('@/components/sidebar/CreateTerminal')>()),
  openTerminalPane: mocks.openTerminalPane,
}))

import { TerminalsList } from './TerminalsList'

const info = (over: Partial<TerminalInfo>): TerminalInfo =>
  ({
    id: 'term-aaaa',
    opener: { kind: 'owner' },
    engine: 'mac-1',
    command: '/bin/zsh -l',
    cwd: '/Users/x',
    rows: 24,
    cols: 80,
    state: 'running',
    name: null,
    secs: 5,
    last_line: '',
    revision: 1,
    ...over,
  }) as TerminalInfo

let unmount = async () => {}
let host: HTMLElement

async function mount() {
  host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root.render(h(QueryClientProvider, { client: qc }, h(TerminalsList)))
  })
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0))
  })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
}

const rows = () => [...host.querySelectorAll<HTMLElement>('[data-user-terminal]')].map((b) => b.dataset.userTerminal)

beforeEach(() => {
  vi.clearAllMocks()
  useUserTerminals.setState({ terminals: [] })
  mocks.shellClose.mockResolvedValue(null)
})
afterEach(async () => {
  await unmount()
  useUserTerminals.setState({ terminals: [] })
})

describe('TerminalsList session terminals', () => {
  test('after a relaunch (empty local store) a live engine shell is listed and opens its node-terminal tile', async () => {
    mocks.terminalsList.mockResolvedValue([info({})])
    await mount()
    expect(mocks.terminalsList).toHaveBeenCalledWith(null)
    expect(rows()).toEqual(['mac-1:term-aaaa'])
    expect(host.textContent).toContain('/bin/zsh -l')
    await act(async () => host.querySelector<HTMLElement>('[data-user-terminal]')!.click())
    const opened = mocks.openTerminalPane.mock.calls[0]![0]
    expect(terminalPath(opened)).toBe(`/terminal/mac-1/term-aaaa?name=${encodeURIComponent('/bin/zsh -l')}`)
  })

  test('a shell in both the local store and the live list is shown once, with the local name', async () => {
    useUserTerminals.setState({ terminals: [{ engine: 'mac-1', shell: 'term-aaaa', name: 'My Mac terminal', node: 'My Mac' }] })
    mocks.terminalsList.mockResolvedValue([info({})])
    await mount()
    expect(rows()).toEqual(['mac-1:term-aaaa'])
    expect(host.textContent).toContain('My Mac terminal')
  })

  test("an agent's PTY job is not a node shell and is not listed", async () => {
    mocks.terminalsList.mockResolvedValue([info({ id: 'j1', opener: { kind: 'agent', session: 's1' } as never })])
    await mount()
    expect(rows()).toEqual([])
  })

  test('End terminal closes the shell with (shell, engine), drops the record and the row is gone after the refetch', async () => {
    useUserTerminals.setState({ terminals: [{ engine: 'mac-1', shell: 'term-aaaa', name: 'My Mac terminal', node: 'My Mac' }] })
    mocks.terminalsList.mockResolvedValueOnce([info({}), info({ id: 'term-bbbb' })]).mockResolvedValue([info({ id: 'term-bbbb' })])
    await mount()
    expect(rows()).toEqual(['mac-1:term-aaaa', 'mac-1:term-bbbb'])
    const end = host.querySelector<HTMLButtonElement>('li:first-child button[aria-label="End terminal"]')!
    expect(end.title).toBe('End terminal')
    await act(async () => end.click())
    expect(mocks.shellClose).toHaveBeenCalledWith('term-aaaa', 'mac-1')
    expect(useUserTerminals.getState().terminals).toEqual([])
    expect(mocks.terminalsList).toHaveBeenCalledTimes(2)
    expect(rows()).toEqual(['mac-1:term-bbbb'])
  })

  test('End terminal on a shell that already exited still removes it', async () => {
    mocks.terminalsList.mockResolvedValueOnce([info({})]).mockResolvedValue([])
    mocks.shellClose.mockRejectedValue(new Error('no such shell'))
    await mount()
    await act(async () => host.querySelector<HTMLButtonElement>('button[aria-label="End terminal"]')!.click())
    expect(rows()).toEqual([])
  })

  test('End terminal is disabled while the close is pending', async () => {
    let finish!: () => void
    mocks.shellClose.mockReturnValue(new Promise<void>((r) => (finish = r)))
    mocks.terminalsList.mockResolvedValue([info({})])
    await mount()
    const end = host.querySelector<HTMLButtonElement>('button[aria-label="End terminal"]')!
    await act(async () => end.click())
    expect(end.disabled).toBe(true)
    await act(async () => finish())
  })
})
