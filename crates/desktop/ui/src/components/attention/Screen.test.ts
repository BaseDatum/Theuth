// 232 §24: `env_access:` items in Attention route to the access-request screen instead of generic ApprovalScreen.
import '@/components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, expect, test, vi } from 'vitest'
import { ATTENTION_FIXTURE } from '@/components/settings/attention-fixtures'
import type * as Router from '@tanstack/react-router'
import type * as Rpc from '@/lib/rpc'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { useConnection } from '@/store/connection'
import { allApprovals, foldEffortEntries, stackKey } from './model'
import { Screen } from './Screen'

vi.mock('@/lib/rpc', async (original) => ({
  ...(await original<typeof Rpc>()),
  useApi: () => ({}),
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => false }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ children }: { children: ReactNode }) => createElement('a', null, children),
  useNavigate: () => () => undefined,
}))
vi.mock('@/components/tasks/queries', async (original) => ({
  ...(await original<object>()),
  useMesh: () => ({ data: undefined }),
  useTask: () => ({ data: undefined }),
  useTasks: () => ({ data: undefined }),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn(), success: vi.fn() }) }))

function render(node: ReactNode): string {
  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  return renderToStaticMarkup(createElement(QueryClientProvider, { client: qc, children: node }))
}

const base = ATTENTION_FIXTURE[0] as AttentionItem

afterEach(() => {
  useConnection.setState({ client: null })
})

test('env_access: items render AccessRequestInboxItem view with enabled working buttons instead of disabled ApprovalScreen', async () => {
  const rpcCalls: Array<{ method: string; params: unknown }> = []
  useConnection.setState({
    client: {
      call: async (method: string, params: unknown) => {
        rpcCalls.push({ method, params })
        if (method === 'list_access_requests') {
          return [
            {
              id: 'ar-0196b4e2',
              session: 'sess-1',
              env: 'acme-prod',
              items: [{ kind: 'aws_profile', name: 'prod-ro', detail: 'ReadOnlyOps' }],
              adds: [],
              widens: ['acme-prod'],
              reason: 'Need AWS profile prod-ro to inspect ECS services',
              scope: 'env',
              status: 'pending',
              created_ms: Date.now(),
            },
          ]
        }
        if (method === 'resolve_access_request') {
          return {
            id: 'ar-0196b4e2',
            session: 'sess-1',
            env: 'acme-prod',
            items: [{ kind: 'aws_profile', name: 'prod-ro', detail: 'ReadOnlyOps' }],
            adds: [],
            widens: ['acme-prod'],
            reason: 'Need AWS profile prod-ro to inspect ECS services',
            scope: 'env',
            status: 'added',
            created_ms: Date.now(),
          }
        }
        return []
      },
    } as never,
    discovery: { phase: 'legacy' } as never,
  })

  const envAccessItem: AttentionItem = {
    ...base,
    id: 'env_access:ar-0196b4e2',
    kind: 'approval',
    approval: null,
    title: 'Access request for acme-prod',
    detail: 'Need AWS profile prod-ro to inspect ECS services',
  }

  const qc = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } })
  const container = document.createElement('div')
  document.body.appendChild(container)
  const root = createRoot(container)
  try {
    await act(async () => {
      root.render(createElement(QueryClientProvider, { client: qc, children: createElement(Screen, { item: envAccessItem }) }))
    })
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20))
    })

    expect(container.querySelector('[data-access-request-inbox="ar-0196b4e2"]')).not.toBeNull()
    expect(container.textContent).toContain('Access request for acme-prod')
    expect(container.textContent).not.toContain('The arguments are in the session.')

    const buttons = Array.from(container.querySelectorAll('button'))
    const addBtn = buttons.find((b) => b.textContent?.includes('Add to acme-prod'))
    const sessionBtn = buttons.find((b) => b.textContent?.includes('This session only'))
    const denyBtn = buttons.find((b) => b.textContent?.trim() === 'Deny')
    const genericAllowBtn = buttons.find((b) => b.textContent?.trim() === 'Allow')

    expect(genericAllowBtn).toBeUndefined()
    expect(addBtn).toBeDefined()
    expect(sessionBtn).toBeDefined()
    expect(denyBtn).toBeDefined()
    expect(addBtn?.disabled).toBe(false)
    expect(sessionBtn?.disabled).toBe(false)
    expect(denyBtn?.disabled).toBe(false)

    await act(async () => {
      addBtn?.click()
      await Promise.resolve()
      await Promise.resolve()
    })

    expect(rpcCalls).toContainEqual({
      method: 'resolve_access_request',
      params: ['ar-0196b4e2', 'add', null],
    })
  } finally {
    await act(async () => {
      root.unmount()
    })
    container.remove()
  }
})

test('env_access: items never fold into generic approval stacks or bulk approval selection', () => {
  const a1: AttentionItem = { ...base, id: 'env_access:ar-1', kind: 'approval', approval: null, tool: 'env_request_access' }
  const a2: AttentionItem = { ...base, id: 'env_access:ar-2', kind: 'approval', approval: null, tool: 'env_request_access' }
  expect(stackKey(a1)).toBeNull()
  const entries = foldEffortEntries([a1, a2])
  expect(entries).toHaveLength(2)
  expect(entries.every((e) => e.type === 'item')).toBe(true)
  expect(allApprovals(entries, new Set([a1.id]))).toBe(false)
})

test('regular approval items still render generic ApprovalScreen', () => {
  const html = render(createElement(Screen, { item: base }))
  expect(html).not.toContain('data-access-request-inbox=')
  expect(html).toContain('>Allow<')
  expect(html).toContain('>Deny<')
})

test('legacy mail items from older engines fall back to generic rendering without crashing', () => {
  const legacyMail: AttentionItem = {
    ...base,
    id: 'mail:personal:m1',
    kind: 'mail',
    approval: null,
    title: 'Ann · Lunch?',
    detail: 'Are we still on for noon?',
  }
  const html = render(createElement(Screen, { item: legacyMail }))
  expect(html).toContain('Ann · Lunch?')
  expect(html).toContain('Are we still on for noon?')
  expect(html).not.toContain('Hand to agent')
})
