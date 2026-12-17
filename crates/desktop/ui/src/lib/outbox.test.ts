import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Info } from '@/rpc/bindings/method.rpc_2dcompose.output'
import { createConnection } from '@/store/connection'
import { HeldCancelled, cancelHeld, deadline, hold, queueing, useOutbox } from './outbox'

const connected = (state: 'open' | 'reconnecting') => {
  const conn = createConnection()
  conn.setState({ info: {} as Info, state })
  return conn
}

beforeEach(() => useOutbox.setState({ held: [] }))
afterEach(() => vi.restoreAllMocks())

test('nothing is held while the connection is open or closed; connecting on cold launch holds until open', async () => {
  expect(hold(connected('open'), { key: 'a', text: 'x' })).toBeNull()
  const closed = connected('open')
  closed.getState().setConnState('closed')
  expect(hold(closed, { key: 'a', text: 'x' })).toBeNull()
  expect(useOutbox.getState().held).toEqual([])

  // Cold launch (`info: null`, `state: 'connecting'`): writes queue and flush once open.
  const cold = createConnection()
  const held = hold(cold, { key: 's1', text: 'hello on cold launch' })!
  expect(held).not.toBeNull()
  expect(useOutbox.getState().held.map((h) => h.text)).toEqual(['hello on cold launch'])
  let released = false
  void held.ready.then(() => { released = true })
  await Promise.resolve()
  expect(released).toBe(false)
  cold.getState().setConnState('open')
  await held.ready
  expect(released).toBe(true)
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

test('deadline: counts open time only: a lost connection stops the clock and it restarts in full once open; a reply beats it', async () => {
  vi.useFakeTimers()
  try {
    const conn = connected('open')
    const late = () => new Error('late')
    const never = deadline(conn, new Promise<never>(() => {}), 15_000, late)
    const outcome = vi.fn()
    never.catch(outcome)
    await vi.advanceTimersByTimeAsync(10_000)
    conn.getState().setConnState('reconnecting')
    await vi.advanceTimersByTimeAsync(60_000)
    expect(outcome).not.toHaveBeenCalled()
    conn.getState().setConnState('open')
    // Unrelated store changes (a retry countdown) do not restart it.
    await vi.advanceTimersByTimeAsync(14_000)
    conn.setState({ attempt: 1 })
    await vi.advanceTimersByTimeAsync(900)
    expect(outcome).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(200)
    expect(outcome).toHaveBeenCalledWith(expect.objectContaining({ message: 'late' }))
    // A held call: the clock never starts while it waits.
    const down = connected('reconnecting')
    const held = hold(down, { key: 'a', text: 'x' })!
    const pending = deadline(down, held.ready, 15_000, late)
    await vi.advanceTimersByTimeAsync(60_000)
    down.getState().setConnState('open')
    await expect(pending).resolves.toBeUndefined()
  } finally {
    vi.useRealTimers()
  }
})
