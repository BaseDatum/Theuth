import '../components/settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { makeApi } from '@/rpc/bindings/client'
import type { ResolvedKey } from '@/rpc/bindings/method.tasks.output'
import { useConnection } from '@/store/connection'

vi.mock('@tanstack/react-router', () => ({
  Link: ({
    to,
    params,
    search,
    children,
    ...rest
  }: {
    to: string
    params?: { id?: string }
    search?: Record<string, unknown>
    children?: ReactNode
    [k: string]: unknown
  }) => {
    const base = params?.id ? to.replace('$id', params.id) : to
    const qs = search && Object.keys(search).length > 0 ? `?${new URLSearchParams(Object.entries(search).map(([k, v]) => [k, String(v)])).toString()}` : ''
    return createElement('a', { ...rest, href: `${base}${qs}` }, children)
  },
}))
vi.mock('@/rpc/capabilities', () => ({ useQuerySupport: () => true }))

const { TaskKeyText } = await import('@/components/chat/TaskKeyText')

const RESOLVED_MAP: Record<string, ResolvedKey> = {
  'T-12': { kind: 'task', id: '019a2071-0000-7000-8000-000000000012', key: 'T-12', title: 'Backfill keys' },
  'T-7': { kind: 'item', id: '019a2071-0000-7000-8000-000000000007', key: 'T-7', title: 'Task keys epic' },
}

const calls: { method: string; params: unknown[] }[] = []
const transport = {
  async call<T>(method: string, params: unknown[]): Promise<T> {
    calls.push({ method, params })
    if (method === 'resolve_task_keys') {
      if (params.length !== 1 || !Array.isArray(params[0])) {
        throw new Error('-32602 invalid params: expected one positional Vec<String>')
      }
      const requested = params[0] as string[]
      const out: Record<string, ResolvedKey> = {}
      for (const k of requested) {
        if (k in RESOLVED_MAP) out[k] = RESOLVED_MAP[k]!
      }
      return out as T
    }
    if (method === 'task_get') {
      if (params.length !== 1 || typeof params[0] !== 'string') {
        throw new Error('-32602 invalid params: expected one positional String')
      }
      return { id: '019a2071-0000-7000-8000-000000000412', key: params[0] } as T
    }
    if (method === 'project_update') {
      return {
        name: params[0],
        key: params[6] ?? null,
        description: null,
        status: 'active',
        icon: null,
        color: null,
        created_ms: 1,
        metadata: {},
        implicit: false,
      } as T
    }
    throw new Error(`unexpected ${method}`)
  },
}

const unmounts: (() => Promise<void>)[] = []
afterEach(async () => {
  for (const u of unmounts.splice(0)) await u()
  calls.length = 0
  useConnection.setState({ api: null })
})

describe('task keys on the wire via real makeApi', () => {
  it('resolve_task_keys sends one positional string array and omits unknown keys', async () => {
    const api = makeApi(transport)
    const res = await api.resolve_task_keys(['T-12', 'NOPE-999', 'T-7'])
    expect(calls).toEqual([{ method: 'resolve_task_keys', params: [['T-12', 'NOPE-999', 'T-7']] }])
    expect(Object.keys(res)).toEqual(['T-12', 'T-7'])
    expect(res['T-12']?.kind).toBe('task')
    expect(res['T-7']?.kind).toBe('item')
    expect(res['NOPE-999']).toBeUndefined()
  })

  it('TaskKeyText resolves candidate keys over makeApi and links only known LETTERS-NUMBER keys', async () => {
    useConnection.setState({ api: makeApi(transport) })
    const host = document.createElement('div')
    document.body.append(host)
    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    const root = createRoot(host)
    await act(async () => {
      root.render(
        createElement(
          QueryClientProvider,
          { client: qc },
          createElement(TaskKeyText, { text: 'Ship T-12 and T-7, skip NOPE-999 and T-I7' }),
        ),
      )
    })
    unmounts.push(async () => {
      await act(async () => root.unmount())
      host.remove()
    })

    await vi.waitFor(() => {
      expect(host.querySelectorAll('a[data-task-key-link]')).toHaveLength(2)
    })
    expect(calls).toEqual([{ method: 'resolve_task_keys', params: [['T-12', 'T-7', 'NOPE-999']] }])
    expect(host.querySelector('a[data-task-key-link="T-12"]')?.getAttribute('href')).toBe('/tasks/T-12')
    expect(host.querySelector('a[data-task-key-link="T-7"]')?.getAttribute('href')).toBe('/tasks?view=items&item=T-7')
    expect(host.querySelector('a[data-task-key-link="NOPE-999"]')).toBeNull()
    expect(host.querySelector('a[data-task-key-link="T-I7"]')).toBeNull()
    expect(host.textContent).toContain('NOPE-999')
    expect(host.textContent).toContain('T-I7')
  })

  it('task_get accepts human key T-412 and project_update sends key as 7th positional param', async () => {
    const api = makeApi(transport)
    await api.task_get('T-412')
    await api.project_update('Theuth', null, null, null, null, null, 'TH')
    expect(calls).toEqual([
      { method: 'task_get', params: ['T-412'] },
      { method: 'project_update', params: ['Theuth', null, null, null, null, null, 'TH'] },
    ])
  })
})
