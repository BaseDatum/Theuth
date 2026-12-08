import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { createConnection } from '@/store/connection'
import { HeldCancelled, cancelHeld, hold, queueing, useOutbox } from './outbox'

const connected = (state: 'open' | 'reconnecting') => {
  const conn = createConnection()
  conn.setState({ info: {} as Info, state })
  return conn
}

beforeEach(() => useOutbox.setState({ held: [] }))
afterEach(() => vi.restoreAllMocks())

test('nothing is held while the connection is open, on a cold start, or on a closed client', () => {
  expect(hold(connected('open'), { key: 'a', text: 'x' })).toBeNull()
  expect(hold(createConnection(), { key: 'a', text: 'x' })).toBeNull()
  const closed = connected('open')
  closed.getState().setConnState('closed')
  expect(hold(closed, { key: 'a', text: 'x' })).toBeNull()
  expect(useOutbox.getState().held).toEqual([])
})

test('held writes are released in the order they were held when the connection opens, and only then', async () => {
  const conn = connected('reconnecting')
  const order: string[] = []
  const first = hold(conn, { key: 'a', text: 'one' })!
  const second = hold(conn, { key: 'b', text: 'two' })!
  void first.ready.then(() => order.push('one'))
  void second.ready.then(() => order.push('two'))
  conn.getState().setConnState('connecting')
  await Promise.resolve()
  expect(order).toEqual([])
  expect(useOutbox.getState().held.map((h) => h.text)).toEqual(['one', 'two'])
  conn.getState().setConnState('open')
  await Promise.all([first.ready, second.ready])
  expect(order).toEqual(['one', 'two'])
  expect(useOutbox.getState().held).toEqual([])
})

test('cancelHeld rejects only the named writes; the rest still go', async () => {
  const conn = connected('reconnecting')
  const gone = hold(conn, { key: 'a', text: 'gone' })!
  const kept = hold(conn, { key: 'a', text: 'kept' })!
  const rejected = expect(gone.ready).rejects.toBeInstanceOf(HeldCancelled)
  cancelHeld([gone.id])
  await rejected
  conn.getState().setConnState('open')
  await expect(kept.ready).resolves.toBeUndefined()
})

test('queueing: additive calls made while down wait and go in order; others fail as before; a failure reaches only its caller', async () => {
  const conn = connected('reconnecting')
  const sent: string[] = []
  const client = {
    call: async <T>(method: string, params: unknown[]): Promise<T> => {
      sent.push(`${method}:${String(params[0])}`)
      if (params[0] === 'bad') throw new Error('refused')
      return method as T
    },
  }
  const { call } = queueing(conn, client)
  const a = call('task_create', ['first'])
  const b = call('task_create', ['bad'])
  const c = call('task_create', ['third'])
  // A destructive call is never queued: it goes straight to the client, which fails it while the socket is down.
  await call('delete_session', ['s1'])
  expect(sent).toEqual(['delete_session:s1'])
  const failed = expect(b).rejects.toThrow('refused')
  conn.getState().setConnState('open')
  await Promise.all([a, c, failed])
  expect(sent).toEqual(['delete_session:s1', 'task_create:first', 'task_create:bad', 'task_create:third'])
  // Open again: straight through.
  await call('task_create', ['fourth'])
  expect(sent.at(-1)).toBe('task_create:fourth')
})
