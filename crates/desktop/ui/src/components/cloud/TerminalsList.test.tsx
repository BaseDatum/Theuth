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
  mesh: undefined as unknown,
  toastError: vi.fn(),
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
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: mocks.mesh }) }))
vi.mock('@/lib/notify', () => ({ notify: { error: mocks.toastError, message: vi.fn() } }))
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

const dialog = () => document.body.querySelector<HTMLElement>('[role="alertdialog"]')
const dialogButton = (name: string) => [...dialog()!.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === name)!
const press = async (b: HTMLElement) => act(async () => b.click())
const confirmEnd = async () => press(dialogButton('End terminal'))
const endButton = (shell: string) => host.querySelector<HTMLButtonElement>(`[data-user-terminal$=":${shell}"]`)!.closest('li')!.querySelector<HTMLButtonElement>('button[aria-label="End terminal"]')!

const rows = () => [...host.querySelectorAll<HTMLElement>('[data-user-terminal]')].map((b) => b.dataset.userTerminal)

beforeEach(() => {
  vi.clearAllMocks()
  useUserTerminals.setState({ terminals: [] })
  mocks.mesh = undefined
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
    await confirmEnd()
    expect(rows()).toEqual([])
    expect(mocks.toastError).not.toHaveBeenCalled()
  })

  test('End terminal is disabled while the close is pending', async () => {
    let finish!: () => void
    mocks.shellClose.mockReturnValue(new Promise<void>((r) => (finish = r)))
    useUserTerminals.setState({ terminals: [{ engine: 'mac-1', shell: 'term-aaaa', name: 'My Mac terminal', node: 'My Mac' }] })
    mocks.terminalsList.mockResolvedValue([info({})])
    await mount()
    const end = host.querySelector<HTMLButtonElement>('button[aria-label="End terminal"]')!
    await act(async () => end.click())
    expect(end.disabled).toBe(true)
    await act(async () => finish())
  })

  test('a failed End shows the error text and still refetches', async () => {
    useUserTerminals.setState({ terminals: [{ engine: 'mac-1', shell: 'term-aaaa', name: 'My Mac terminal', node: 'My Mac' }] })
    mocks.terminalsList.mockResolvedValue([info({})])
    mocks.shellClose.mockRejectedValue(new Error('peer unreachable'))
    await mount()
    await press(endButton('term-aaaa'))
    expect(mocks.toastError).toHaveBeenCalledWith('peer unreachable')
    expect(mocks.terminalsList).toHaveBeenCalledTimes(2)
  })

  test('the node column names the peer from the mesh instead of its raw engine id', async () => {
    mocks.mesh = { self_id: 'self-1', self_name: 'My Mac', peers: [{ id: 'mac-1', name: 'Studio', reachable: true, last_seen_ms: 0, path: 'lan' }] }
    mocks.terminalsList.mockResolvedValue([info({})])
    await mount()
    const row = host.querySelector('[data-user-terminal]')!
    expect(row.textContent).toContain('Studio')
    expect(row.textContent).not.toContain('mac-1')
  })

  test("a record with engine '' and a live row carrying the engine's own mesh id are one terminal", async () => {
    mocks.mesh = { self_id: 'self-1', self_name: 'My Mac', peers: [] }
    useUserTerminals.setState({ terminals: [{ engine: '', shell: 'term-aaaa', name: 'My Mac terminal', node: 'My Mac' }] })
    mocks.terminalsList.mockResolvedValue([info({ engine: 'self-1' })])
    await mount()
    expect(rows()).toEqual([':term-aaaa'])
  })
})

describe('End confirm', () => {
  const record = (over: object = {}) => ({ engine: 'mac-1', shell: 'term-aaaa', name: 'My Mac terminal', node: 'My Mac', ...over })

  test('a plain New terminal record ends at once, no dialog', async () => {
    useUserTerminals.setState({ terminals: [record()] })
    mocks.terminalsList.mockResolvedValue([info({})])
    await mount()
    await press(endButton('term-aaaa'))
    expect(dialog()).toBeNull()
    expect(mocks.shellClose).toHaveBeenCalledWith('term-aaaa', 'mac-1')
  })

  test.each([
    ['an Open in CLI record (endsOnClose)', () => useUserTerminals.setState({ terminals: [record({ endsOnClose: true })] }), 'term-aaaa'],
    ["the engine's main shell", () => useUserTerminals.setState({ terminals: [record({ shell: 'main' })] }), 'main'],
    ['an engine-only row (after a relaunch)', () => {}, 'term-aaaa'],
  ])('%s asks first and closes nothing until End terminal is pressed', async (_name, seed, shell) => {
    seed()
    mocks.terminalsList.mockResolvedValue([info({ id: shell })])
    await mount()
    await press(endButton(shell))
    expect(dialog()!.textContent).toContain('End this terminal?')
    expect(dialog()!.textContent).toContain('Anything running in it stops.')
    expect(mocks.shellClose).not.toHaveBeenCalled()
    await confirmEnd()
    expect(mocks.shellClose).toHaveBeenCalledWith(shell, 'mac-1')
    expect(dialog()).toBeNull()
  })

  test('Cancel and Esc close the dialog and end nothing; focus starts on Cancel', async () => {
    useUserTerminals.setState({ terminals: [record({ endsOnClose: true })] })
    mocks.terminalsList.mockResolvedValue([info({})])
    await mount()
    await press(endButton('term-aaaa'))
    expect(document.activeElement).toBe(dialogButton('Cancel'))
    await press(dialogButton('Cancel'))
    expect(dialog()).toBeNull()
    await press(endButton('term-aaaa'))
    await act(async () => {
      dialog()!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    })
    expect(dialog()).toBeNull()
    expect(mocks.shellClose).not.toHaveBeenCalled()
    expect(useUserTerminals.getState().terminals).toHaveLength(1)
  })
})
