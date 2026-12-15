// "Sign-ins open in theuth's browser" is the engine's value (`browser_settings_get` / `browser_settings_set`) with
// localStorage as the offline fallback. Real `makeApi` over a recording transport verifies exact wire methods & params.
import '../components/settings/test-dom'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import { makeApi } from '@/rpc/bindings/client'
import { disconnected } from '@/rpc/discovery'
import { type ConnectionApi, createConnection } from '@/store/connection'

const KEY = 'oauth-in-tile'

type Call = { method: string; params: unknown[] }
type Engine = {
  calls: Call[]
  value: boolean
  down: Error | undefined
  refuse: Error | undefined
  sent: (method: string) => Call[]
}

const wire = <T>(v: unknown): T => JSON.parse(JSON.stringify(v))

function connect(value: boolean): { conn: ConnectionApi; engine: Engine } {
  const engine: Engine = {
    calls: [],
    value,
    down: undefined,
    refuse: undefined,
    sent: (m) => engine.calls.filter((c) => c.method === m),
  }
  const transport = {
    async call<T>(method: string, params: unknown[]): Promise<T> {
      engine.calls.push({ method, params })
      if (engine.down) throw engine.down
      if (method === 'browser_settings_get') return wire<T>({ oauth_in_tile: engine.value })
      if (method === 'browser_settings_set') {
        if (engine.refuse) throw engine.refuse
        const on = params[0]
        if (typeof on !== 'boolean') throw new Error('bad params')
        engine.value = on
        return wire<T>({ oauth_in_tile: on })
      }
      throw new Error(`unexpected ${method}`)
    },
  }
  const conn = createConnection()
  conn.setState({ state: 'open', api: makeApi(transport), discovery: { ...disconnected(), phase: 'legacy' } })
  return { conn, engine }
}

const fresh = async () => {
  vi.resetModules()
  return import('@/lib/oauth-tile-settings')
}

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

test('browser_settings_get hydrates the store and localStorage with exact wire params [] and engine wins over stale local value', async () => {
  localStorage.setItem(KEY, 'false')
  let m = await fresh()
  expect(m.useOauthTileSettings.getState().inTile).toBe(false)
  const on = connect(true)
  unbind = m.bindOauthTileSettings(on.conn)
  await vi.waitFor(() => expect(m.useOauthTileSettings.getState().inTile).toBe(true))
  expect(localStorage.getItem(KEY)).toBe('true')
  expect(on.engine.sent('browser_settings_get')).toEqual([{ method: 'browser_settings_get', params: [] }])
  unbind()

  localStorage.setItem(KEY, 'true')
  m = await fresh()
  const off = connect(false)
  unbind = m.bindOauthTileSettings(off.conn)
  await vi.waitFor(() => expect(m.useOauthTileSettings.getState().inTile).toBe(false))
  expect(localStorage.getItem(KEY)).toBe('false')
})

test('setInTile calls browser_settings_set with exact positional boolean param and rolls back on error', async () => {
  const m = await fresh()
  const { conn, engine } = connect(false)
  unbind = m.bindOauthTileSettings(conn)
  await vi.waitFor(() => expect(engine.sent('browser_settings_get')).toHaveLength(1))

  await m.useOauthTileSettings.getState().setInTile(true)
  expect(engine.sent('browser_settings_set')).toEqual([{ method: 'browser_settings_set', params: [true] }])
  expect(m.useOauthTileSettings.getState().inTile).toBe(true)
  expect(localStorage.getItem(KEY)).toBe('true')

  engine.refuse = new Error('owner only')
  await m.useOauthTileSettings.getState().setInTile(false)
  expect(engine.sent('browser_settings_set').map((c) => c.params)).toEqual([[true], [false]])
  expect(m.useOauthTileSettings.getState().inTile).toBe(true)
  expect(localStorage.getItem(KEY)).toBe('true')
  expect(m.useOauthTileSettings.getState().error).toBe('owner only')
})
