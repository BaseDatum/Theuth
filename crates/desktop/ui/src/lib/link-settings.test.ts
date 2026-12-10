// "Open links in theuth's browser" is the engine's value (`open_links_in_tile_get` / `open_links_in_tile_set`) with
// localStorage as the offline fallback. Real `makeApi` over a recording transport: the calls are exactly what the engine
// takes (`open_links_in_tile_set(on)` positional, `open_links_in_tile_get()` none).
import '../components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { makeApi } from '@/rpc/bindings/client'
import { disconnected } from '@/rpc/discovery'
import { type ConnectionApi, createConnection } from '@/store/connection'

const KEY = 'open-links-in-tile'

type Call = { method: string; params: unknown[] }
type Engine = {
  calls: Call[]
  /** The engine's stored value. */
  value: boolean
  /** Every call fails with this until cleared. */
  down: Error | undefined
  /** Only `open_links_in_tile_set` fails. */
  refuse: Error | undefined
  /** While set, `open_links_in_tile_set` waits for it to resolve. */
  hold: PromiseWithResolvers<void> | undefined
  sent: (method: string) => Call[]
}

/** What the socket hands back is JSON: no cast needed to give the transport its generic result. */
const wire = <T>(v: unknown): T => JSON.parse(JSON.stringify(v))

/** A connection whose api is the real `makeApi` over an in-memory engine. */
function connect(value: boolean): { conn: ConnectionApi; engine: Engine } {
  const engine: Engine = { calls: [], value, down: undefined, refuse: undefined, hold: undefined, sent: (m) => engine.calls.filter((c) => c.method === m) }
  const transport = {
    async call<T>(method: string, params: unknown[]): Promise<T> {
      engine.calls.push({ method, params })
      if (engine.down) throw engine.down
      if (method === 'open_links_in_tile_get') return wire<T>({ open_links_in_tile: engine.value })
      if (method === 'open_links_in_tile_set') {
        await engine.hold?.promise
        if (engine.refuse) throw engine.refuse
        const on = params[0]
        if (typeof on !== 'boolean') throw new Error('bad params')
        engine.value = on
        return wire<T>({ open_links_in_tile: on })
      }
      throw new Error(`unexpected ${method}`)
    },
  }
  const conn = createConnection()
  conn.setState({ state: 'open', api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })
  return { conn, engine }
}

/** The module afresh, as at app start: it reads localStorage when created. */
const fresh = async () => {
  vi.resetModules()
  return import('@/lib/link-settings')
}

const settle = () => vi.waitFor(() => expect(true).toBe(true))
let unbind = () => {}

beforeEach(() => {
  localStorage.clear()
  vi.useRealTimers()
})
afterEach(() => {
  unbind()
  unbind = () => {}
  vi.useRealTimers()
})

test('the engine value hydrates the store and localStorage, true and false, and the engine wins over a stale local value', async () => {
  localStorage.setItem(KEY, 'false')
  let m = await fresh()
  expect(m.useLinkSettings.getState().inTile).toBe(false) // first paint: local
  const on = connect(true)
  unbind = m.bindLinkSettings(on.conn)
  await vi.waitFor(() => expect(m.useLinkSettings.getState().inTile).toBe(true))
  expect(localStorage.getItem(KEY)).toBe('true')
  expect(on.engine.sent('open_links_in_tile_get')).toEqual([{ method: 'open_links_in_tile_get', params: [] }])
  unbind()

  localStorage.setItem(KEY, 'true')
  m = await fresh()
  expect(m.useLinkSettings.getState().inTile).toBe(true)
  const off = connect(false)
  unbind = m.bindLinkSettings(off.conn)
  await vi.waitFor(() => expect(m.useLinkSettings.getState().inTile).toBe(false))
  expect(localStorage.getItem(KEY)).toBe('false')
})

test('an engine that cannot be reached (read fails, not open, or no such method) keeps the local value', async () => {
  localStorage.setItem(KEY, 'true')
  const m = await fresh()
  const down = connect(false)
  down.engine.down = new Error('socket closed')
  unbind = m.bindLinkSettings(down.conn)
  await vi.waitFor(() => expect(down.engine.sent('open_links_in_tile_get')).toHaveLength(1))
  await settle()
  expect(m.useLinkSettings.getState().inTile).toBe(true)
  expect(localStorage.getItem(KEY)).toBe('true')
  unbind()

  const closed = connect(false)
  closed.conn.setState({ state: 'reconnecting' })
  unbind = m.bindLinkSettings(closed.conn)
  await settle()
  expect(closed.engine.calls).toEqual([])
  expect(m.useLinkSettings.getState().inTile).toBe(true)
  // A change with no engine to ask is local only: no error, the value is kept for the next start.
  await m.useLinkSettings.getState().setInTile(false)
  expect(closed.engine.calls).toEqual([])
  expect(m.useLinkSettings.getState().error).toBeNull()
  expect(localStorage.getItem(KEY)).toBe('false')
})

test('setInTile shows the value at once, writes localStorage through, and calls open_links_in_tile_set with {on} exactly; the reply is kept', async () => {
  const m = await fresh()
  const { conn, engine } = connect(false)
  unbind = m.bindLinkSettings(conn)
  await vi.waitFor(() => expect(engine.sent('open_links_in_tile_get')).toHaveLength(1))
  engine.hold = Promise.withResolvers<void>()
  const pending = m.useLinkSettings.getState().setInTile(true)
  // Optimistic: before the engine answers.
  expect(m.useLinkSettings.getState().inTile).toBe(true)
  expect(localStorage.getItem(KEY)).toBe('true')
  await vi.waitFor(() => expect(engine.sent('open_links_in_tile_set')).toEqual([{ method: 'open_links_in_tile_set', params: [true] }]))
  engine.hold.resolve()
  await pending
  expect(engine.value).toBe(true)
  expect(m.useLinkSettings.getState()).toMatchObject({ inTile: true, error: null })

  await m.useLinkSettings.getState().setInTile(false)
  expect(engine.sent('open_links_in_tile_set').map((c) => c.params)).toEqual([[true], [false]])
  expect(m.useLinkSettings.getState().inTile).toBe(false)
  expect(localStorage.getItem(KEY)).toBe('false')
})

test('a refused set reverts the store and localStorage and leaves the error for the Settings row', async () => {
  const m = await fresh()
  const { conn, engine } = connect(false)
  unbind = m.bindLinkSettings(conn)
  await vi.waitFor(() => expect(engine.sent('open_links_in_tile_get')).toHaveLength(1))
  engine.refuse = new Error('ui_settings is read-only')
  const pending = m.useLinkSettings.getState().setInTile(true)
  expect(m.useLinkSettings.getState().inTile).toBe(true) // optimistic first
  await pending
  expect(m.useLinkSettings.getState()).toMatchObject({ inTile: false, error: 'ui_settings is read-only' })
  expect(localStorage.getItem(KEY)).toBe('false')
  expect(engine.value).toBe(false)
  // The next change clears the old refusal.
  engine.refuse = undefined
  await m.useLinkSettings.getState().setInTile(true)
  expect(m.useLinkSettings.getState()).toMatchObject({ inTile: true, error: null })
})

test('a read that started before a change never lands over it', async () => {
  const m = await fresh()
  const { conn, engine } = connect(false)
  unbind = m.bindLinkSettings(conn) // reads false, answers after the change below
  await m.useLinkSettings.getState().setInTile(true)
  await settle()
  expect(engine.value).toBe(true)
  expect(m.useLinkSettings.getState().inTile).toBe(true)
})

test('window focus re-reads the engine, at most once per 10 s, and not at all without the engine', async () => {
  vi.useFakeTimers()
  const m = await fresh()
  const { conn, engine } = connect(false)
  unbind = m.bindLinkSettings(conn)
  await vi.waitFor(() => expect(localStorage.getItem(KEY)).toBe('false')) // the connect read landed
  const focus = () => window.dispatchEvent(new Event('focus'))
  focus()
  vi.advanceTimersByTime(9_000)
  focus()
  await settle()
  expect(engine.sent('open_links_in_tile_get')).toHaveLength(1) // still inside the 10 s
  engine.value = true // another device changed it
  vi.advanceTimersByTime(1_500)
  focus()
  focus()
  await vi.waitFor(() => expect(m.useLinkSettings.getState().inTile).toBe(true))
  expect(engine.sent('open_links_in_tile_get')).toHaveLength(2) // one read for the two focuses
  expect(localStorage.getItem(KEY)).toBe('true')
  unbind()
  vi.advanceTimersByTime(60_000)
  focus()
  await settle()
  expect(engine.sent('open_links_in_tile_get')).toHaveLength(2) // unbound: no listener left
})

test('a reconnect reads again', async () => {
  const m = await fresh()
  const { conn, engine } = connect(false)
  unbind = m.bindLinkSettings(conn)
  await vi.waitFor(() => expect(engine.sent('open_links_in_tile_get')).toHaveLength(1))
  engine.value = true
  conn.setState({ state: 'reconnecting' })
  conn.setState({ state: 'open' })
  await vi.waitFor(() => expect(m.useLinkSettings.getState().inTile).toBe(true))
  expect(engine.sent('open_links_in_tile_get')).toHaveLength(2)
})
