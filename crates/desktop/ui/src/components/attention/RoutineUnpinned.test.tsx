import '../settings/test-dom'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, createElement, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type * as Rpc from '@/lib/rpc'
import type * as Capabilities from '@/rpc/capabilities'
import type * as Tasks from '@/components/tasks/queries'
import type * as Router from '@tanstack/react-router'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'
import { KindActions } from './actions'
import { itemLabel } from './labels'
import { useItemError } from './queries'

const env = vi.hoisted(() => ({ unsupported: false, api: { pin_schedule: vi.fn(), attention_snooze_many: vi.fn() } as Record<string, ReturnType<typeof vi.fn>> }))
vi.mock('@/lib/rpc', async (original) => ({ ...(await original<typeof Rpc>()), useApi: () => env.api }))
vi.mock('@/rpc/capabilities', async (original) => ({ ...(await original<typeof Capabilities>()), useSupported: () => !env.unsupported }))
vi.mock('@/components/tasks/queries', async (original) => ({ ...(await original<typeof Tasks>()), useMesh: () => ({ data: { self_id: 'eng-self', self_name: 'mac-1', peers: [] } }) }))
vi.mock('@tanstack/react-router', async (original) => ({
  ...(await original<typeof Router>()),
  Link: ({ to, params, children }: { to: string; params?: Record<string, string>; children: ReactNode }) =>
    createElement('a', { href: to.replace(/\$(\w+)/g, (_, k: string) => params?.[k] ?? '') }, children),
}))
vi.mock('@/lib/notify', () => ({ notify: Object.assign(vi.fn(), { error: vi.fn(), message: vi.fn() }) }))

const item = (id: string, o: Partial<AttentionItem> = {}) =>
  ({ id, kind: 'home', title: 't', detail: 'd', at_ms: 0, waiting_since_ms: 0, agent: null, task: null, score: 0, reasons: [], ...o }) as unknown as AttentionItem

let host: HTMLElement
let root: ReturnType<typeof createRoot>
beforeEach(() => {
  env.unsupported = false
  env.api.pin_schedule!.mockReset()
  host = document.createElement('div')
  document.body.append(host)
  root = createRoot(host)
})
afterEach(async () => {
  await act(async () => root.unmount())
  host.remove()
})

const mount = (node: ReactNode) => act(async () => root.render(createElement(QueryClientProvider, { client: new QueryClient({ defaultOptions: { queries: { retry: false } } }) }, node)))
const button = (text: string) => [...host.querySelectorAll('button')].find((b) => b.textContent?.trim() === text) as HTMLButtonElement | undefined

test('g) a routine_unpinned item: Open routine links the routine, Run on this machine pins it here', async () => {
  env.api.pin_schedule!.mockResolvedValue({})
  await mount(createElement(KindActions, { item: item('routine_unpinned:nightly-ops') }))
  expect(host.querySelector('a')?.getAttribute('href')).toBe('/routines/nightly-ops/overview')
  expect(host.querySelector('a')?.textContent).toBe('Open routine')
  await act(async () => button('Run on this machine')!.click())
  expect(env.api.pin_schedule).toHaveBeenCalledWith('nightly-ops', null)
  expect(itemLabel({ id: 'routine_unpinned:nightly-ops', kind: 'home' })).toBe('machine not pinned')
})

test('g) without pin_schedule the item keeps Open routine and has no pin action', async () => {
  env.unsupported = true
  await mount(createElement(KindActions, { item: item('routine_unpinned:nightly-ops') }))
  expect(host.querySelector('a')?.textContent).toBe('Open routine')
  expect(button('Run on this machine')).toBeUndefined()
})

test('g) a failed pin stays on the item as its error and the button is usable again', async () => {
  env.api.pin_schedule!.mockRejectedValue(new Error('no such schedule'))
  function Probe() {
    const err = useItemError(['routine_unpinned:gone'])
    return createElement('span', { id: 'err' }, err)
  }
  await mount(createElement('div', null, createElement(KindActions, { item: item('routine_unpinned:gone') }), createElement(Probe)))
  await act(async () => button('Run on this machine')!.click())
  expect(host.querySelector('#err')?.textContent).toContain('no such schedule')
  expect(button('Run on this machine')!.disabled).toBe(false)
})

test('g) other home items keep their actions', async () => {
  await mount(createElement(KindActions, { item: item('node:engine-lab-0001') }))
  expect(button('Move them to mac-1')).toBeDefined()
  expect(button('Keep waiting')).toBeDefined()
  expect(button('Run on this machine')).toBeUndefined()
  expect(host.textContent).not.toContain('Open routine')
})
