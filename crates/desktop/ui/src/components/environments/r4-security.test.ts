// 232 R4 security & mock-gap regression tests:
// - M10: non-Machine envs always save guard: 'sandboxed' (NewFromParentDialog, PrimitiveEditor)
// - M10: ApprovalCard 'Turn <env> off' also denies the pending approval
// - MINOR: dedicated env_request renderer (ApprovalCard + MessageTool)
// - MINOR: EnvironmentsPopover '+ New' button opens NewFromParentDialog & shows auto-off remaining time
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type * as Router from '@tanstack/react-router'
import type * as Rpc from '@/lib/rpc'
import { queryKeys } from '@/lib/rpc'
import type { ApprovalRequested } from '@/rpc/bindings/event.rpc_2estream.output'
import { useConnection } from '@/store/connection'
import type { Entry } from '@/store/sessions'
import { ApprovalCard, turnOffEnvAndDeny } from '@/components/chat/ApprovalCard'
import { MessageTool } from '@/components/chat/MessageTool'
import { EnvironmentsPopover } from './EnvironmentsPopover'
import { NewFromParentDialog } from './NewFromParentDialog'
import { EnvironmentEditor } from './PrimitiveEditor'
import { emptyEnvironment } from './helpers'
import type { Environment, EnvironmentSummary, SessionEnvironmentsState } from './types'

const rpcMocks = vi.hoisted(() => ({
  resolve_approval: vi.fn(async () => true),
  list_sessions: vi.fn(async () => []),
  navigate: vi.fn(),
}))

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({
    resolve_approval: rpcMocks.resolve_approval,
    list_sessions: rpcMocks.list_sessions,
  }),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children, to }: { children: ReactNode; to?: string }) =>
    createElement('a', { href: to ?? '#' }, children),
  useNavigate: () => rpcMocks.navigate,
}))

vi.mock('@/components/tasks/queries', () => ({
  useMesh: () => ({ data: { self_id: 'me', peers: [] } }),
}))

vi.mock('@/lib/notify', () => ({
  notify: Object.assign(vi.fn(), {
    error: vi.fn(),
    info: vi.fn(),
    message: vi.fn(),
    success: vi.fn(),
  }),
}))

const PROD_SUMMARY: EnvironmentSummary = {
  name: 'acme-prod',
  title: 'Acme Prod',
  parent: 'machine',
  color: 'orange',
  status: 'approved',
  rules: 'ask_all',
  fence: 'standard',
  guard: 'sandboxed',
  auto_off: '30m',
  primitive_counts: { var: 1, secret: 2, file: 1, path: 0, host: 3, mcp: 1 },
  checks_passed: true,
  active_sessions: ['sess-1'],
}

afterEach(() => {
  rpcMocks.resolve_approval.mockClear()
  rpcMocks.list_sessions.mockClear()
  rpcMocks.navigate.mockClear()
  useConnection.setState({ client: null })
})

async function mount(node: ReactNode, qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })) {
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  await act(async () => {
    root.render(createElement(QueryClientProvider, { client: qc, children: node }))
  })
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20))
  })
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

describe('M10: non-Machine environments never save guard: off', () => {
  test('NewFromParentDialog saves guard: sandboxed even with open fence and 0 removed items', async () => {
    const putPayloads: Environment[] = []
    useConnection.setState({
      client: {
        call: async (method: string, params: unknown[]) => {
          if (method === 'list_environments') return []
          if (method === 'get_machine_inventory') return { engine: 'me', scanned_at_ms: 0, items: [] }
          if (method === 'put_environment') {
            const env = params[0] as Environment
            putPayloads.push(env)
            return env
          }
          return null
        },
      } as never,
      discovery: { phase: 'legacy' } as never,
    })

    const onCreated = vi.fn()
    const mounted = await mount(
      createElement(NewFromParentDialog, {
        open: true,
        onOpenChange: vi.fn(),
        onCreated,
      }),
    )
    try {
      const nameInput = document.getElementById('env-new-name') as HTMLInputElement | null
      expect(nameInput).not.toBeNull()
      await act(async () => {
        const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')?.set
        setter?.call(nameInput, 'dev-sandbox')
        nameInput!.dispatchEvent(new Event('input', { bubbles: true }))
      })

      const submitBtn = Array.from(document.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Create draft'),
      )
      expect(submitBtn).toBeDefined()
      expect(submitBtn?.disabled).toBe(false)

      await act(async () => {
        submitBtn?.click()
        await Promise.resolve()
        await Promise.resolve()
      })

      expect(putPayloads).toHaveLength(1)
      expect(putPayloads[0]?.name).toBe('dev-sandbox')
      expect(putPayloads[0]?.policy.fence).toBe('open')
      expect(putPayloads[0]?.policy.guard).toBe('sandboxed')
      expect(onCreated).toHaveBeenCalledWith('dev-sandbox')
    } finally {
      await mounted.unmount()
    }
  })

  test('PrimitiveEditor sets guard: sandboxed when updating fence on a legacy guard: off env', async () => {
    const legacyDraft: Environment = {
      ...emptyEnvironment('legacy-env', 'Legacy Env'),
      policy: {
        ...emptyEnvironment('legacy-env', 'Legacy Env').policy,
        fence: 'standard',
        guard: 'off',
      },
    }
    const updates: Environment[] = []
    const mounted = await mount(
      createElement(EnvironmentEditor, {
        draft: legacyDraft,
        onChange: (next) => updates.push(next),
      }),
    )
    try {
      const openBtn = Array.from(mounted.container.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Network: normal'),
      )
      expect(openBtn).toBeDefined()
      await act(async () => {
        openBtn?.click()
      })
      expect(updates).toHaveLength(1)
      expect(updates[0]?.policy.fence).toBe('open')
      expect(updates[0]?.policy.guard).toBe('sandboxed')
    } finally {
      await mounted.unmount()
    }
  })
})

describe('M10: ApprovalCard Turn <env> off also denies the pending approval', () => {
  test('turnOffEnvAndDeny turns off, invalidates, then denies in order', async () => {
    const order: string[] = []
    await turnOffEnvAndDeny({
      turnOff: async () => {
        order.push('turnOff')
      },
      invalidate: () => {
        order.push('invalidate')
      },
      onTurnedOff: () => {
        order.push('toast')
      },
      deny: async () => {
        order.push('deny')
      },
    })
    expect(order).toEqual(['turnOff', 'invalidate', 'toast', 'deny'])
  })

  test('turnOffEnvAndDeny does not deny when turning off fails', async () => {
    const deny = vi.fn(async () => undefined)
    await expect(
      turnOffEnvAndDeny({
        turnOff: async () => {
          throw new Error('rpc failed')
        },
        invalidate: vi.fn(),
        deny,
      }),
    ).rejects.toThrow('rpc failed')
    expect(deny).not.toHaveBeenCalled()
  })

  test('clicking Turn acme-prod off calls set_session_environments(false) and resolve_approval(deny)', async () => {
    const envCalls: Array<{ method: string; params: unknown }> = []
    useConnection.setState({
      client: {
        call: async (method: string, params: unknown) => {
          envCalls.push({ method, params })
          if (method === 'get_session_environments') {
            return { active: [], inherited: [] }
          }
          return { active: [], inherited: [] }
        },
      } as never,
      discovery: { phase: 'legacy' } as never,
    })

    const approval: ApprovalRequested = {
      type: 'ApprovalRequested',
      id: 'ap-env-1',
      session: '0190a5b2-0000-7000-8000-000000000001',
      tool: 'shell',
      args: { command: 'aws s3 ls' },
      risk: 'mutating',
      human_only: false,
      always_ask: true,
      always_ask_why: { kind: 'environment', name: 'acme-prod' } as never,
    }

    const mounted = await mount(createElement(ApprovalCard, { approval }))
    try {
      const turnOffBtn = Array.from(mounted.container.querySelectorAll('button')).find((b) =>
        b.textContent?.includes('Turn acme-prod off'),
      )
      expect(turnOffBtn).toBeDefined()

      await act(async () => {
        turnOffBtn?.click()
        await Promise.resolve()
        await Promise.resolve()
      })

      expect(envCalls).toContainEqual({
        method: 'set_session_environments',
        params: [approval.session, 'acme-prod', false],
      })
      expect(rpcMocks.resolve_approval).toHaveBeenCalledWith('ap-env-1', 'deny')
    } finally {
      await mounted.unmount()
    }
  })
})

describe('MINOR: dedicated env_request renderer (mock §4)', () => {
  test('ApprovalCard renders one-press Turn on <env> · <auto_off> / Not now card for env_request', async () => {
    const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
    qc.setQueryData(queryKeys.environments, [PROD_SUMMARY])

    const approval: ApprovalRequested = {
      type: 'ApprovalRequested',
      id: 'ap-req-1',
      session: '0190a5b2-0000-7000-8000-000000000001',
      tool: 'env_request',
      args: { names: ['acme-prod'], reason: 'Inspect ECS tasks in prod' },
      risk: 'mutating',
      human_only: true,
    }

    const mounted = await mount(createElement(ApprovalCard, { approval }), qc)
    try {
      expect(mounted.container.querySelector('[data-env-request-approval="acme-prod"]')).not.toBeNull()
      expect(mounted.container.textContent).toContain('Inspect ECS tasks in prod')
      expect(mounted.container.textContent).not.toContain('approval: env_request')

      const buttons = Array.from(mounted.container.querySelectorAll('button'))
      const allowBtn = buttons.find((b) => b.textContent?.includes('Turn on Acme Prod · 30m'))
      const denyBtn = buttons.find((b) => b.textContent?.trim() === 'Not now')
      expect(allowBtn).toBeDefined()
      expect(denyBtn).toBeDefined()

      await act(async () => {
        allowBtn?.click()
        await Promise.resolve()
      })
      expect(rpcMocks.resolve_approval).toHaveBeenCalledWith('ap-req-1', 'allow')

      rpcMocks.resolve_approval.mockClear()
      await act(async () => {
        denyBtn?.click()
        await Promise.resolve()
      })
      expect(rpcMocks.resolve_approval).toHaveBeenCalledWith('ap-req-1', 'deny')
    } finally {
      await mounted.unmount()
    }
  })

  test('MessageTool renders dedicated EnvRequestCard instead of generic JSON PlainTool', () => {
    const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
    qc.setQueryData(queryKeys.environments, [PROD_SUMMARY])

    const tool: Extract<Entry, { kind: 'tool' }> = {
      kind: 'tool',
      id: 't-1',
      callId: 'call-1',
      name: 'env_request',
      args: { names: ['acme-prod'], reason: 'Need prod AWS access' },
      pending: false,
      child: false,
      result: {
        output: 'activated: [acme-prod]; denied: []',
        isError: false,
        files: [],
      },
    }

    const html = renderToStaticMarkup(
      createElement(QueryClientProvider, {
        client: qc,
        children: createElement(MessageTool, { tool, session: 'sess-1' }),
      }),
    )
    expect(html).toContain('data-env-request-card="acme-prod"')
    expect(html).toContain('Turned on Acme Prod')
    expect(html).toContain('Need prod AWS access')
    expect(html).not.toContain('"activated"')
  })
})

describe('MINOR: EnvironmentsPopover + New button and auto-off remaining time', () => {
  test('renders + New button that opens NewFromParentDialog and shows remaining auto-off countdown', async () => {
    const sessionState: SessionEnvironmentsState = {
      active: [
        {
          name: 'acme-prod',
          title: 'Acme Prod',
          color: 'orange',
          rules: 'ask_all',
          fence: 'standard',
          guard: 'sandboxed',
          expires_at_ms: Date.now() + 18 * 60_000,
        },
      ],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }
    useConnection.setState({
      client: {
        call: async (method: string) => {
          if (method === 'list_environments') return [PROD_SUMMARY]
          if (method === 'get_session_environments') return sessionState
          if (method === 'get_machine_inventory') return { engine: 'me', scanned_at_ms: 0, items: [] }
          return null
        },
      } as never,
      discovery: { phase: 'legacy' } as never,
    })

    const mounted = await mount(
      createElement(EnvironmentsPopover, {
        session: 'sess-1',
        open: true,
        onOpenChange: vi.fn(),
      }),
    )
    try {
      expect(document.body.textContent).toContain('auto-off in')
      const newBtn = document.querySelector('[data-environments-popover-new]') as HTMLButtonElement | null
      expect(newBtn).not.toBeNull()
      expect(newBtn?.textContent).toContain('New')

      await act(async () => {
        newBtn?.click()
        await Promise.resolve()
        await Promise.resolve()
      })

      expect(document.body.textContent).toContain('New environment from Machine')
    } finally {
      await mounted.unmount()
    }
  })
})
