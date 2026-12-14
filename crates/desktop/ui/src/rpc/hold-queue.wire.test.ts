// The wire half of "Stop and hold queue": what `makeApi` over the real client puts on the socket (positional params,
// openrpc `cancel(session, scope, reason, hold_queue)`, `queue_release_held(session, ids?)`, `queue_discard_held(session, ids?)`).
import { IDBFactory } from 'fake-indexeddb'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { makeApi } from '@/rpc/bindings/client'
import { PARAM_NAMES } from '@/rpc/bindings/param-names'
import { RpcClient } from './client'
import { sharedDiscoveryCache } from './discovery-cache'
import type { ConnState, DropReason, Transport } from './transport'

class Fake implements Transport {
  sent: { id: number; method: string; params: unknown[] }[] = []
  message: (t: string) => void = () => {}
  state: (s: ConnState, why?: DropReason) => void = () => {}
  connect(): Promise<void> {
    return Promise.resolve()
  }
  send(t: string): void {
    const r = JSON.parse(t) as { id: number; method: string; params: unknown[] }
    if (r.method === 'rpc.capabilities') this.message(JSON.stringify({ jsonrpc: '2.0', id: r.id, error: { code: -32601, message: 'legacy fixture' } }))
    else {
      this.sent.push(r)
      this.message(JSON.stringify({ jsonrpc: '2.0', id: r.id, result: r.method === 'cancel' ? null : [] }))
    }
  }
  onMessage(cb: (t: string) => void): void {
    this.message = cb
  }
  onState(cb: (s: ConnState, why?: DropReason) => void): void {
    this.state = cb
  }
  reset(): void {}
  close(): void {}
}

beforeEach(() => {
  vi.stubGlobal('document', Object.assign(new EventTarget(), { visibilityState: 'visible' }))
  vi.stubGlobal('window', new EventTarget())
  vi.stubGlobal('indexedDB', new IDBFactory())
  sharedDiscoveryCache.reset()
})
afterEach(() => {
  sharedDiscoveryCache.reset()
  vi.unstubAllGlobals()
})

async function api() {
  const t = new Fake()
  const c = new RpcClient(t)
  t.state('open')
  await new Promise((r) => setTimeout(r, 0))
  return { t, api: makeApi(c) }
}

test('cancel with hold_queue sends it as the 4th positional param; a plain Stop sends three and no fourth', async () => {
  const { t, api: a } = await api()
  await a.cancel('s1', 'root', 'stop', true)
  await a.cancel('s1', 'root', 'stop')
  expect(t.sent.map((r) => [r.method, r.params])).toEqual([
    ['cancel', ['s1', 'root', 'stop', true]],
    ['cancel', ['s1', 'root', 'stop']],
  ])
  expect(PARAM_NAMES.cancel).toEqual(['session', 'scope', 'reason', 'hold_queue'])
})

test('queue_release_held and queue_discard_held take the session and optionally the ids', async () => {
  const { t, api: a } = await api()
  await a.queue_release_held('s1')
  await a.queue_release_held('s1', ['i1'])
  await a.queue_discard_held('s1', ['i1'])
  await a.queue_discard_held('s1')
  expect(t.sent.map((r) => [r.method, r.params])).toEqual([
    ['queue_release_held', ['s1']],
    ['queue_release_held', ['s1', ['i1']]],
    ['queue_discard_held', ['s1', ['i1']]],
    ['queue_discard_held', ['s1']],
  ])
  expect(PARAM_NAMES.queue_release_held).toEqual(['session', 'ids'])
  expect(PARAM_NAMES.queue_discard_held).toEqual(['session', 'ids'])
})

test('queue_release_held with ids puts the id array, in the caller order, as the 2nd positional param; without ids there is no 2nd param', async () => {
  const { t, api: a } = await api()
  await a.queue_release_held('s1', ['i2', 'i1'])
  await a.queue_release_held('s1')
  const [withIds, without] = t.sent
  expect(withIds).toMatchObject({ method: 'queue_release_held', params: ['s1', ['i2', 'i1']] })
  expect(without?.params).toHaveLength(1)
  expect(PARAM_NAMES.queue_release_held).toEqual(['session', 'ids'])
})
