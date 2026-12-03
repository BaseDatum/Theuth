import '@/lib/panes.testing'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement as h } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { ExtendedApi } from '@/lib/rpc'
import type { TerminalListPage, TerminalRecord } from '@/lib/terminal-history-types'
import type { Discovery } from '@/rpc/discovery'
import {
  type LibrarySourceContext,
  type LibrarySourceResult,
  librarySources,
} from '../librarySources'
import { terminalHistorySource } from './terminalHistory'
import { terminalsSource } from './terminals'

const mocks = vi.hoisted(() => ({
  supported: true,
  navigate: vi.fn(),
  list: vi.fn<(_filter: unknown) => Promise<TerminalListPage>>(),
  del: vi.fn<(_id: string) => Promise<boolean>>(),
}))

vi.mock('@/rpc/capabilities', () => ({
  useQuerySupport: () => mocks.supported,
}))

vi.mock('@/lib/popout', () => ({
  POPOUT: false,
  canPopout: () => false,
  isPopout: () => false,
  openPopout: vi.fn(),
}))

const sampleRecord = (overrides: Partial<TerminalRecord> = {}): TerminalRecord => ({
  id: '01JABCDEFGHJKMNPQRSTVWXYZ0',
  kind: 'agent_pty',
  engine: 'build-box',
  opener: { kind: 'session', id: 'sess-1', engine: 'build-box' },
  session_id: 'sess-1',
  job_id: 'j3',
  call_id: 'call-3',
  name: 'cargo build',
  command: 'cargo build --release',
  cwd: '/workspace/theuth',
  last_cwd: '/workspace/theuth/crates',
  state: 'settled',
  exit: 'exited 0',
  exit_code: 0,
  started_ms: 1_700_000_000_000,
  ended_ms: 1_700_000_012_000,
  rows: 40,
  cols: 120,
  agent_visible: true,
  visible_sessions: ['sess-1'],
  pinned: false,
  has_shell_integration: true,
  total_raw_bytes: 2048,
  total_plain_bytes: 1024,
  raw_truncated_bytes: 0,
  raw_head_bytes: 0,
  raw_compressed: true,
  disk_bytes: 900,
  plain_summary: 'Finished release',
  updated_ms: 1_700_000_012_000,
  ...overrides,
})

const discovery: Discovery = {
  phase: 'legacy',
  capabilities: null,
  document: null,
  unavailable: new Set(),
}

let unmount = async () => {}

beforeEach(() => {
  mocks.supported = true
  mocks.navigate.mockReset()
  mocks.list.mockReset()
  mocks.del.mockReset()
})

afterEach(async () => {
  await unmount()
})

describe('terminalHistorySource Library adapter', () => {
  test('is registered in librarySources right after terminalsSource with terminal/history metadata', () => {
    expect(terminalHistorySource.type).toBe('terminal')
    expect(terminalHistorySource.label).toBe('Terminals')
    expect(terminalHistorySource.subTypes).toEqual([{ value: 'history', label: 'History' }])

    const liveIdx = librarySources.indexOf(terminalsSource)
    const histIdx = librarySources.indexOf(terminalHistorySource)
    expect(liveIdx).toBeGreaterThanOrEqual(0)
    expect(histIdx).toBe(liveIdx + 1)
  })

  test('maps terminal_history_list records to LibraryRow and navigates on open()', async () => {
    const recNamed = sampleRecord()
    const recFallbackTitle = sampleRecord({
      id: '01JABCDEFGHJKMNPQRSTVWXYZ1',
      name: null,
      command: 'pytest -q',
      engine: '',
      cwd: '/repo',
      last_cwd: null,
      state: 'running',
      exit: null,
      exit_code: null,
      updated_ms: 1_700_000_050_000,
    })

    mocks.list.mockResolvedValue({
      records: [recNamed, recFallbackTitle],
      next_cursor: null,
      has_more: false,
    })
    mocks.del.mockResolvedValue(true)

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    let result: LibrarySourceResult | null = null

    const ctx: LibrarySourceContext = {
      active: true,
      typeSelected: true,
      activeSubs: new Set(),
      projectsBySession: new Map([['sess-1', 'theuth']]),
      discovery,
      api: {
        terminal_history_list: mocks.list,
        terminal_history_delete: mocks.del,
      } as unknown as ExtendedApi,
      queryClient: qc,
      navigate: mocks.navigate,
      canPopout: false,
    }

    function Probe({ sourceCtx }: { sourceCtx: LibrarySourceContext }) {
      result = terminalHistorySource.useRows(sourceCtx)
      return null
    }

    unmount = async () => {
      await act(async () => root.unmount())
      host.remove()
    }

    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe, { sourceCtx: ctx })))
    })
    await act(async () => {
      await new Promise<void>((resolve) => setTimeout(resolve, 0))
    })

    expect(mocks.list).toHaveBeenCalledWith({ limit: 100 })
    expect(result!.available).toBe(true)
    expect(result!.rows).toHaveLength(2)

    const [first, second] = result!.rows
    expect(first).toMatchObject({
      id: recNamed.id,
      type: 'terminal',
      sub: 'history',
      title: 'cargo build',
      project: 'theuth',
      updatedAt: 1_700_000_012_000,
      badge: 'exited 0',
      meta: '/workspace/theuth/crates · build-box',
    })
    expect(second).toMatchObject({
      id: recFallbackTitle.id,
      type: 'terminal',
      sub: 'history',
      title: 'pytest -q',
      updatedAt: 1_700_000_050_000,
      badge: 'running',
      statusTone: 'live',
      meta: '/repo · local',
    })

    first!.open()
    expect(mocks.navigate).toHaveBeenCalledWith({
      to: '/terminals/$id',
      params: { id: recNamed.id },
    })

    await first!.onDelete?.()
    expect(mocks.del).toHaveBeenCalledWith(recNamed.id)
  })

  test('calls hooks unconditionally when active or supported toggles (Rules of Hooks)', async () => {
    mocks.list.mockResolvedValue({ records: [], next_cursor: null, has_more: false })

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    let result: LibrarySourceResult | null = null

    const baseCtx: LibrarySourceContext = {
      active: false,
      typeSelected: false,
      activeSubs: new Set(),
      projectsBySession: new Map(),
      discovery,
      api: {
        terminal_history_list: mocks.list,
        terminal_history_delete: mocks.del,
      } as unknown as ExtendedApi,
      queryClient: qc,
      navigate: mocks.navigate,
      canPopout: false,
    }

    function Probe({ active }: { active: boolean }) {
      result = terminalHistorySource.useRows({ ...baseCtx, active })
      return null
    }

    unmount = async () => {
      await act(async () => root.unmount())
      host.remove()
    }

    mocks.supported = false
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe, { active: false })))
    })
    expect(result!.available).toBe(false)
    expect(mocks.list).not.toHaveBeenCalled()

    mocks.supported = true
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe, { active: true })))
    })
    expect(result!.available).toBe(true)
    expect(mocks.list).toHaveBeenCalledOnce()

    mocks.supported = false
    await act(async () => {
      root.render(h(QueryClientProvider, { client: qc }, h(Probe, { active: false })))
    })
    expect(result!.available).toBe(false)
  })
})
