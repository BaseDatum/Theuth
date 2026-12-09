import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h, createRef } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { AttachRef } from '@/lib/attach'
import type { TerminalInfo } from '@/rpc/bindings/method.agent.output'
import { useUserTerminals } from '@/store/terminals'

const mocks = vi.hoisted(() => ({ terminalsList: vi.fn() }))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof import('@/lib/rpc')>()),
  useApi: () => ({ terminals_list: mocks.terminalsList }),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: (methods: string[]) => methods.includes('terminals_list') }))
vi.mock('@/components/tasks/queries', () => ({ useMesh: () => ({ data: undefined }) }))
vi.mock('@/components/notes/useNotes', () => ({ useNotes: () => ({ data: [] }) }))

import { AttachPicker } from './AttachPicker'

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

async function mount(onAttach: (refs: AttachRef[]) => void = () => {}) {
  const host = document.body.appendChild(document.createElement('div'))
  const root = createRoot(host)
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  await act(async () => {
    root.render(
      h(QueryClientProvider, { client: qc }, h(AttachPicker, { session: null, open: true, anchor: createRef<HTMLElement>(), onClose: () => {}, onAttach })),
    )
  })
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20))
  })
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  useUserTerminals.setState({ terminals: [] })
})
afterEach(async () => {
  await unmount()
  useUserTerminals.setState({ terminals: [] })
})

test("offers the engine's owner shell and an agent's PTY job (every terminal, no kind left out)", async () => {
  mocks.terminalsList.mockResolvedValue([
    info({}),
    info({ id: 'j1', opener: { kind: 'agent', session: 's1' } as never, command: 'npm run dev' }),
  ])
  await mount()
  expect(mocks.terminalsList).toHaveBeenCalledWith(null)
  const text = document.body.textContent ?? ''
  expect(text).toContain('/bin/zsh -l')
  expect(text).toContain('npm run dev')
})

test('attaching the PTY job row refers to it as <engine>:<id> with its command as the title', async () => {
  mocks.terminalsList.mockResolvedValue([info({ id: 'j1', opener: { kind: 'agent', session: 's1' } as never, command: 'npm run dev' })])
  const onAttach = vi.fn()
  await mount(onAttach)
  const item = [...document.body.querySelectorAll<HTMLElement>('[cmdk-item]')].find((i) => i.textContent?.includes('npm run dev'))!
  await act(async () => item.click())
  expect(onAttach).toHaveBeenCalledTimes(1)
  expect(onAttach.mock.calls[0]![0]).toMatchObject([{ kind: 'terminal', id: 'mac-1:j1', title: 'npm run dev' }])
})

test('the footer carries Done and no keyboard-shortcut hint line', async () => {
  mocks.terminalsList.mockResolvedValue([])
  await mount()
  const text = document.body.textContent ?? ''
  expect([...document.body.querySelectorAll('button')].some((b) => b.textContent === 'Done')).toBe(true)
  expect(document.body.querySelectorAll('kbd')).toHaveLength(0)
  for (const hint of ['⏎ attach', '⌘⏎ add', '⇥ tabs', '→ preview']) expect(text).not.toContain(hint)
})
