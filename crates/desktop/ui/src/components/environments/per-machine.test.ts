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
import { ENGINE_CALL_ERROR } from '@/lib/engine-call'
import type { Machine } from '@/lib/mesh-machines'
import { queryKeys } from '@/lib/rpc'
import { LOCAL } from '@/link/engines'
import type { Api } from '@/rpc/bindings/client'
import { RpcError } from '@/rpc/client'
import { useConnection } from '@/store/connection'
import { AccessRequestCard } from './AccessRequestCard'
import { formatEnvError } from './api'
import { EnvDraftCard } from './EnvDraftCard'
import { EnvLoginCard } from './EnvLoginCard'
import { EnvRequestCard } from './EnvRequestCard'
import { EnvironmentDetailPage } from './EnvironmentDetailPage'
import { EnvironmentsSettings } from './EnvironmentsSettings'
import { EnvironmentsPopover } from './EnvironmentsPopover'
import type { Environment, EnvironmentSummary, SessionEnvironmentsState } from './types'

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

  test('EnvironmentsPopover lists environments of the session owner engine via engine_call', async () => {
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
      createElement(EnvironmentsPopover, {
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

  test('EnvironmentsPopover resets stale remote picked machine to null when opening a local session environment (joint review #5)', async () => {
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
      createElement(EnvironmentsPopover, {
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

  test('EnvDraftCard, EnvLoginCard, EnvRequestCard, and AccessRequestCard route reads to session owner engine and disable press-gated actions on remote sessions (joint review #6)', async () => {
    const engineCalls: Array<{ engine: string; method: string; params: unknown }> = []
    const api = {
      list_sessions: vi.fn(async () => [{ id: 'sess-remote', here: false, owner: 'p50-1' }]),
      list_environments: vi.fn(async () => []),
      list_access_requests: vi.fn(async () => []),
      approve_environment: vi.fn(),
      run_environment_login: vi.fn(),
      resolve_access_request: vi.fn(),
      engine_call: vi.fn(async (engine: string, method: string, params: unknown) => {
        engineCalls.push({ engine, method, params })
        if (method === 'list_environments') return [{ ...REMOTE_ENV, status: 'draft' }]
        if (method === 'list_access_requests') {
          return [
            {
              id: 'req-1',
              session: 'sess-remote',
              env: 'linux-gpu',
              items: [{ kind: 'host', name: 'api.example.com' }],
              adds: [],
              widens: ['linux-gpu'],
              reason: 'Need API access',
              status: 'pending',
              created_ms: 1,
            },
          ]
        }
        return null
      }),
    }
    useConnection.setState({
      api: api as unknown as Api,
      client: null,
      discovery: { phase: 'legacy' } as never,
    })

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    qc.setQueryData(['mesh'], { peers: [{ id: 'p50-1', name: 'P50' }] })
    qc.setQueryData(queryKeys.sessions, [{ id: 'sess-remote', here: false, owner: 'p50-1' }])

    const draftTool = {
      kind: 'tool' as const,
      id: 't1',
      callId: 'c1',
      child: false,
      name: 'env_draft',
      args: { name: 'linux-gpu' },
      pending: false,
      result: { output: JSON.stringify({ names: ['linux-gpu'] }), isError: false, files: [] },
    }
    const loginTool = {
      kind: 'tool' as const,
      id: 't2',
      callId: 'c2',
      child: false,
      name: 'env_login',
      args: { env: 'linux-gpu', login: 'aws-sso' },
      pending: false,
      result: { output: JSON.stringify({ env: 'linux-gpu', login: 'aws-sso' }), isError: false, files: [] },
    }
    const reqTool = {
      kind: 'tool' as const,
      id: 't3',
      callId: 'c3',
      child: false,
      name: 'env_request',
      args: { names: ['linux-gpu'] },
      pending: false,
      result: { output: JSON.stringify({ names: ['linux-gpu'], activated: ['linux-gpu'], denied: [] }), isError: false, files: [] },
    }
    const accessTool = {
      kind: 'tool' as const,
      id: 't4',
      callId: 'c4',
      child: false,
      name: 'env_request_access',
      args: { env: 'linux-gpu' },
      pending: false,
      result: { output: JSON.stringify({ request_id: 'req-1', env: 'linux-gpu', status: 'pending' }), isError: false, files: [] },
    }

    const { container, unmount } = await mount(
      createElement(
        'div',
        null,
        createElement(EnvDraftCard, { tool: draftTool, session: 'sess-remote' }),
        createElement(EnvLoginCard, { tool: loginTool, session: 'sess-remote' }),
        createElement(EnvRequestCard, { tool: reqTool, session: 'sess-remote' }),
        createElement(AccessRequestCard, { tool: accessTool, session: 'sess-remote' }),
      ),
      qc,
    )

    try {
      // All environment/access reads routed to remote owner engine p50-1, never local.
      expect(engineCalls.some((c) => c.engine === 'p50-1' && c.method === 'list_environments')).toBe(true)
      expect(engineCalls.some((c) => c.engine === 'p50-1' && c.method === 'list_access_requests')).toBe(true)
      expect(api.list_environments).not.toHaveBeenCalled()
      expect(api.list_access_requests).not.toHaveBeenCalled()

      // Press-gated buttons (Approve, Sign in, Add to linux-gpu, This session only, Deny) are disabled with direct-connection tooltip.
      const buttons = [...container.querySelectorAll('button')]
      for (const label of ['Approve', 'Sign in', 'Add to linux-gpu', 'This session only', 'Deny']) {
        const btn = buttons.find((b) => b.textContent?.includes(label))
        expect(btn, `button "${label}"`).toBeDefined()
        expect(btn!.disabled, `button "${label}" should be disabled on remote session`).toBe(true)
        expect(btn!.title).toContain('direct connection to P50')
      }
    } finally {
      await unmount()
    }
  })

  test('remote machine Settings and DetailPage disable press-gated buttons with tooltip, skip check_environment_logins over engine_call, and format needsPress error (joint review #7)', async () => {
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
    const draftEnv: EnvironmentSummary = { ...REMOTE_ENV, name: 'draft-box', title: 'Draft Box', status: 'draft' }
    const archivedEnv: EnvironmentSummary = { ...REMOTE_ENV, name: 'old-box', title: 'Old Box', status: 'archived', archived: true }
    const detailEnv: Environment = {
      name: 'draft-box',
      title: 'Draft Box',
      parent: 'machine',
      color: 'blue',
      status: 'draft',
      created_by: 'human',
      policy: { rules: 'normal', fence: 'open', guard: 'sandboxed', auto_off: null, inherit_to_subagents: false },
      primitives: [{ kind: 'login', name: 'aws-sso', command: 'aws sso login' }],
      checks: null,
    }
    const hubApi = {
      list_environments: vi.fn(async () => []),
      get_environment: vi.fn(async () => detailEnv),
      check_environment_logins: vi.fn(async () => ({ logins: [] })),
      get_machine_inventory: vi.fn(async () => ({ engine: 'mac-1', scanned_at_ms: 0, items: [] })),
      engine_call: vi.fn(async (engine: string, method: string, params: unknown) => {
        forwardedCalls.push({ engine, method, params })
        if (method === 'info') return { name: 'P50', engine: 'p50-1' }
        if (method === 'list_environments') return [draftEnv, archivedEnv]
        if (method === 'get_environment') return detailEnv
        if (method === 'get_machine_inventory') return { engine: 'p50-1', scanned_at_ms: 1700000000000, items: [] }
        if (method === 'check_environment_logins') throw new RpcError(ENGINE_CALL_ERROR.needsPress, 'needs press')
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

    // 1. Settings list disables Approve & Unarchive on remote machine with direct-connection tooltip.
    const listMount = await mount(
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
    try {
      // Expand Archived section so Unarchive button renders.
      const archivedToggle = [...listMount.container.querySelectorAll('button')].find((b) =>
        b.textContent?.includes('Archived (1)'),
      )
      expect(archivedToggle).toBeDefined()
      await act(async () => {
        archivedToggle!.click()
      })
      const approveBtn = [...listMount.container.querySelectorAll('button')].find((b) => b.textContent?.includes('Approve'))
      const unarchiveBtn = [...listMount.container.querySelectorAll('button')].find((b) => b.textContent?.includes('Unarchive'))
      expect(approveBtn?.disabled).toBe(true)
      expect(approveBtn?.title).toContain('direct connection to P50')
      expect(unarchiveBtn?.disabled).toBe(true)
      expect(unarchiveBtn?.title).toContain('direct connection to P50')
    } finally {
      await listMount.unmount()
    }

    // 2. Detail page for env with login primitive NEVER fires check_environment_logins and disables press-gated buttons.
    const detailMount = await mount(
      createElement(
        SettingsMachinesProvider,
        { value: settings },
        createElement(EnvironmentDetailPage, { name: 'draft-box' }),
      ),
      qc,
    )
    try {
      expect(forwardedCalls.some((c) => c.method === 'check_environment_logins')).toBe(false)
      expect(hubApi.check_environment_logins).not.toHaveBeenCalled()
      for (const label of ['Approve', 'Check status', 'Sign in']) {
        const btn = [...detailMount.container.querySelectorAll('button')].find((b) => b.textContent?.includes(label))
        expect(btn, `detail button "${label}"`).toBeDefined()
        expect(btn!.disabled, `detail button "${label}" should be disabled on remote`).toBe(true)
        expect(btn!.title).toContain('direct connection to P50')
      }
    } finally {
      await detailMount.unmount()
    }

    // 3. formatEnvError handles -32054 NEEDS_PRESS with a direct-connection explanation.
    const needsPressErr = new RpcError(ENGINE_CALL_ERROR.needsPress, 'approve_environment needs the owner press')
    expect(formatEnvError(needsPressErr, 'P50')).toContain('direct connection to P50')
  })

  test('EnvDraftCard and EnvLoginCard render safely without an active connection and disable actions (joint review #9)', async () => {
    useConnection.setState({ api: null, client: null })
    const draftTool = {
      kind: 'tool' as const,
      id: 't-offline-1',
      callId: 'c-offline-1',
      child: false,
      name: 'env_draft',
      args: { name: 'offline-env' },
      pending: false,
      result: { output: JSON.stringify({ names: ['offline-env'] }), isError: false, files: [] },
    }
    const loginTool = {
      kind: 'tool' as const,
      id: 't-offline-2',
      callId: 'c-offline-2',
      child: false,
      name: 'env_login',
      args: { env: 'offline-env', login: 'sso' },
      pending: false,
      result: { output: JSON.stringify({ env: 'offline-env', login: 'sso' }), isError: false, files: [] },
    }

    const { container, unmount } = await mount(
      createElement(
        'div',
        null,
        createElement(EnvDraftCard, { tool: draftTool, session: 's-offline' }),
        createElement(EnvLoginCard, { tool: loginTool, session: 's-offline' }),
      ),
    )
    try {
      const approveBtn = [...container.querySelectorAll('button')].find((b) => b.textContent?.includes('Approve'))
      const signInBtn = [...container.querySelectorAll('button')].find((b) => b.textContent?.includes('Sign in'))
      expect(approveBtn?.disabled).toBe(true)
      expect(signInBtn?.disabled).toBe(true)
    } finally {
      await unmount()
    }
  })
})
