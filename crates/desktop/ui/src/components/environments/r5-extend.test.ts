// 232 R5: Auto-off extend regression tests (EnvironmentsPopover auto-off row + EnvChipsBar chip menu + API).
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import type * as Router from '@tanstack/react-router'
import { useConnection } from '@/store/connection'
import { environmentsApi } from './api'
import { EnvChipsBar } from './EnvChipsBar'
import { EnvironmentsPopover } from './EnvironmentsPopover'
import type { ActiveEnvSummary, EnvironmentSummary, SessionEnvironmentsState } from './types'

const mocks = vi.hoisted(() => ({
  navigate: vi.fn(),
}))

vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children, to }: { children: ReactNode; to?: string }) =>
    createElement('a', { href: to ?? '#' }, children),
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

const TIMED_SUMMARY: EnvironmentSummary = {
  name: 'acme-prod',
  title: 'Acme Prod',
  parent: 'machine',
  color: 'orange',
  status: 'approved',
  rules: 'ask_all',
  fence: 'standard',
  guard: 'sandboxed',
  auto_off: '30m',
  primitive_counts: { var: 1, secret: 1, file: 0, path: 0, host: 1, mcp: 0 },
  checks_passed: true,
  active_sessions: ['sess-r5'],
}

const TIMED_ACTIVE: ActiveEnvSummary = {
  name: 'acme-prod',
  title: 'Acme Prod',
  parent: 'machine',
  color: 'orange',
  rules: 'ask_all',
  fence: 'standard',
  guard: 'sandboxed',
  expires_at_ms: Date.now() + 15 * 60_000,
  needs_login: false,
  login_expires_at_ms: null,
}

afterEach(() => {
  mocks.navigate.mockClear()
  useConnection.setState({ client: null })
  document.body.innerHTML = ''
})

async function mount(node: ReactNode, qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })) {
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  await act(async () => {
    root.render(createElement(QueryClientProvider, { client: qc, children: node }))
  })
  await act(async () => {
    await new Promise((r) => setTimeout(r, 30))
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

describe('R5: extend_session_environment UI & API', () => {
  test('environmentsApi.extend_session_environment sends exact RPC method and parameters', async () => {
    const calls: Array<{ method: string; params: unknown[] }> = []
    const api = environmentsApi({
      call: async <T,>(method: string, params: unknown[] = []): Promise<T> => {
        calls.push({ method, params })
        return [TIMED_ACTIVE] as unknown as T
      },
    })

    const res1 = await api.extend_session_environment('sess-1', 'acme-prod')
    const res2 = await api.extend_session_environment('sess-1', 'acme-prod', 45)
    expect(res1).toHaveLength(1)
    expect(res2).toHaveLength(1)
    expect(calls).toEqual([
      { method: 'extend_session_environment', params: ['sess-1', 'acme-prod', null] },
      { method: 'extend_session_environment', params: ['sess-1', 'acme-prod', 45] },
    ])
  })

  test('EnvironmentsPopover renders Extend button in auto-off row and calls extend_session_environment', async () => {
    const extendCalls: unknown[][] = []
    const sessionState: SessionEnvironmentsState = {
      active: [TIMED_ACTIVE],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }
    useConnection.setState({
      client: {
        call: async (method: string, params: unknown[]) => {
          if (method === 'list_environments') return [TIMED_SUMMARY]
          if (method === 'get_session_environments') return sessionState
          if (method === 'extend_session_environment') {
            extendCalls.push(params)
            return [{ ...TIMED_ACTIVE, expires_at_ms: Date.now() + 30 * 60_000 }]
          }
          return null
        },
      } as never,
      discovery: { phase: 'legacy' } as never,
    })

    const { unmount } = await mount(
      createElement(EnvironmentsPopover, {
        session: 'sess-r5',
        open: true,
        onOpenChange: () => {},
      }),
    )

    const row = document.querySelector('[data-env-auto-off-row]')
    expect(row?.textContent).toContain('auto-off in')
    expect(row?.textContent).toContain('Extend')

    const extendBtn = document.querySelector('[data-env-extend="acme-prod"]') as HTMLButtonElement | null
    expect(extendBtn).not.toBeNull()
    await act(async () => {
      extendBtn!.click()
      await new Promise((r) => setTimeout(r, 20))
    })

    expect(extendCalls).toEqual([['sess-r5', 'acme-prod', null]])
    await unmount()
  })

  test('EnvChipsBar chip menu exposes Extend and calls extend_session_environment', async () => {
    const extendCalls: unknown[][] = []
    const sessionState: SessionEnvironmentsState = {
      active: [TIMED_ACTIVE],
      inherited: [],
      pending_off: [],
      running_jobs: {},
      available: [],
    }
    useConnection.setState({
      client: {
        call: async (method: string, params: unknown[]) => {
          if (method === 'get_session_environments') return sessionState
          if (method === 'extend_session_environment') {
            extendCalls.push(params)
            return [{ ...TIMED_ACTIVE, expires_at_ms: Date.now() + 30 * 60_000 }]
          }
          return null
        },
      } as never,
      discovery: { phase: 'legacy' } as never,
    })

    const { unmount } = await mount(
      createElement(EnvChipsBar, {
        session: 'sess-r5',
        active: [TIMED_ACTIVE],
      }),
    )

    const trigger = document.querySelector('[data-env-chip-menu="acme-prod"]') as HTMLButtonElement | null
    expect(trigger).not.toBeNull()

    // Open Radix dropdown menu via keyboard (jsdom has no PointerEvent constructor)
    await act(async () => {
      trigger!.focus()
      trigger!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
      await new Promise((r) => setTimeout(r, 30))
    })

    const extendItem = document.querySelector('[data-env-chip-extend="acme-prod"]') as HTMLElement | null
    expect(extendItem).not.toBeNull()
    expect(extendItem!.textContent).toContain('Extend')

    await act(async () => {
      extendItem!.click()
      await new Promise((r) => setTimeout(r, 20))
    })

    expect(extendCalls).toEqual([['sess-r5', 'acme-prod', null]])
    await unmount()
  })
})
