// 232 §25: Per-machine environments UI tests (MachineScope forwarding + session owner engine).
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type * as Router from '@tanstack/react-router'
import {
  MachineScope,
  type SettingsMachines,
  SettingsMachinesProvider,
  aimedAt,
  usePickedMachine,
} from '@/components/settings/machine-target'
import type { Machine } from '@/lib/mesh-machines'
import { LOCAL } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import { useConnection } from '@/store/connection'
import { EnvironmentsSettings } from './EnvironmentsSettings'
import { EnvironmentsSheet } from './EnvironmentsSheet'
import type { EnvironmentSummary, SessionEnvironmentsState } from './types'

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children, to, onClick }: { children: ReactNode; to?: string; onClick?: () => void }) =>
    createElement('a', { href: to ?? '#', onClick: (e: Event) => { e.preventDefault(); onClick?.() } }, children),
  useNavigate: () => mocks.navigate,
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), {
    error: vi.fn(),
    info: vi.fn(),
    message: vi.fn(),
    success: vi.fn(),
  }),
}))

const REMOTE_ENV: EnvironmentSummary = {
  name: 'linux-gpu',
  title: 'Linux GPU Box',
  parent: 'machine',
  color: 'blue',
  status: 'approved',
  rules: 'normal',
  fence: 'open',
  guard: 'sandboxed',
  auto_off: null,
  primitive_counts: { var: 1, secret: 0, file: 0, path: 0, host: 0, mcp: 0 },
  checks_passed: true,
  active_sessions: [],
}

afterEach(() => {
  mocks.navigate.mockClear()
  useConnection.setState({ client: null, api: null })
  document.body.innerHTML = ''
})

async function mount(node: ReactNode, qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })) {
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  await act(async () => {
    root.render(createElement(QueryClientProvider, { client: qc, children: node }))
  })
  for (let i = 0; i < 3; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25))
    })
  }
  return {
    container,
    unmount: async () => {
      await act(async () => {
        root.unmount()
      })
      container.remove()
    },
  }
}

describe('232 §25: per-machine environments UI', () => {
  test('EnvironmentsSettings inside MachineScope forwards list_environments and get_machine_inventory to the picked engine', async () => {
    const forwardedCalls: Array<{ engine: string; method: string; params: unknown }> = []
    const mac: Machine = {
      id: 'mac-1',
      name: 'Mac',
      kind: 'local',
      connected: true,
      client: LOCAL,
      forwarded: false,
      hub: true,
      online: true,
      sealed: false,
      path: null,
    }
    const p50: Machine = {
      id: 'p50-1',
      name: 'P50',
      kind: 'peer',
      connected: false,
      client: LOCAL,
      forwarded: true,
      hub: false,
      online: true,
      sealed: false,
      path: 'direct',
    }
    const hubApi = {
      list_environments: vi.fn(async () => []),
      get_machine_inventory: vi.fn(async () => ({ engine: 'mac-1', scanned_at_ms: 0, items: [] })),
      engine_call: vi.fn(async (engine: string, method: string, params: unknown) => {
        forwardedCalls.push({ engine, method, params })
        if (method === 'info') return { name: 'P50', engine: 'p50-1' }
        if (method === 'list_environments') return [REMOTE_ENV]
        if (method === 'get_machine_inventory') return { engine: 'p50-1', scanned_at_ms: 1700000000000, items: [] }
        return null
      }),
    }
    useConnection.setState({
      api: hubApi as unknown as Api,
      discovery: { phase: 'legacy' } as never,
    })

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    const settings: SettingsMachines = {
      machines: [mac, p50],
      target: p50,
      connected: mac,
      api: hubApi as unknown as Api,
      local: hubApi as unknown as Api,
      meshClient: LOCAL,
      qc,
      tab: null,
      open: () => {},
    }

    const { container, unmount } = await mount(
      createElement(
        SettingsMachinesProvider,
        { value: settings },
        createElement(MachineScope, {
          machine: aimedAt({ scope: 'machine' }, p50),
          children: createElement(EnvironmentsSettings, { focus: null, progress: null }),
        }),
      ),
      qc,
    )

    expect(forwardedCalls.some((c) => c.engine === 'p50-1' && c.method === 'list_environments')).toBe(true)
    expect(forwardedCalls.some((c) => c.engine === 'p50-1' && c.method === 'get_machine_inventory')).toBe(true)
    expect(hubApi.list_environments).not.toHaveBeenCalled()
    expect(container.textContent).toContain('Linux GPU Box')
    await unmount()
  })

  test('EnvironmentsSheet lists environments of the session owner engine via engine_call', async () => {
    const engineCalls: Array<{ engine: string; method: string; params: unknown }> = []
    const sessionState: SessionEnvironmentsState = {
      active: [],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }
    const api = {
      list_sessions: vi.fn(async () => [{ id: 'sess-remote', here: false, owner: 'p50-1' }]),
      get_session_environments: vi.fn(async () => sessionState),
      set_session_environments: vi.fn(async () => sessionState),
      list_environments: vi.fn(async () => []),
      engine_call: vi.fn(async (engine: string, method: string, params: unknown) => {
        engineCalls.push({ engine, method, params })
        if (method === 'list_environments') return [REMOTE_ENV]
        return null
      }),
    }
    useConnection.setState({
      api: api as unknown as Api,
      client: null,
      discovery: { phase: 'legacy' } as never,
    })

    const { unmount } = await mount(
      createElement(EnvironmentsSheet, {
        session: 'sess-remote',
        open: true,
        onOpenChange: () => {},
      }),
    )

    expect(engineCalls).toContainEqual({ engine: 'p50-1', method: 'list_environments', params: {} })
    expect(api.get_session_environments).toHaveBeenCalledWith('sess-remote')
    expect(document.body.textContent).toContain('Linux GPU Box')
    await unmount()
  })

  test('EnvironmentsSheet resets stale remote picked machine to null when opening a local session environment (joint review #5)', async () => {
    usePickedMachine.getState().pick('peer-linux')
    expect(usePickedMachine.getState().picked).toBe('peer-linux')

    const sessionState: SessionEnvironmentsState = {
      active: [],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }
    const api = {
      list_sessions: vi.fn(async () => [{ id: 'sess-local', here: true, owner: 'mac-1' }]),
      get_session_environments: vi.fn(async () => sessionState),
      set_session_environments: vi.fn(async () => sessionState),
      list_environments: vi.fn(async () => [{ ...REMOTE_ENV, name: 'local-aws', title: 'Local AWS' }]),
      engine_call: vi.fn(),
    }
    useConnection.setState({
      api: api as unknown as Api,
      client: null,
      discovery: { phase: 'legacy' } as never,
    })

    const { unmount } = await mount(
      createElement(EnvironmentsSheet, {
        session: 'sess-local',
        open: true,
        onOpenChange: () => {},
      }),
    )

    const link = [...document.body.querySelectorAll('a')].find((a) => a.textContent?.includes('Local AWS'))
    expect(link).toBeDefined()
    await act(async () => {
      link!.click()
    })
    expect(usePickedMachine.getState().picked).toBeNull()
    await unmount()
  })
})
