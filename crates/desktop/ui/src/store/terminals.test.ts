import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import {
  TERMINAL_SESSIONS_STORAGE_KEY,
  freshShellId,
  terminalKey,
  terminalName,
  terminalPath,
  useTerminalSessions,
  useUserTerminals,
} from './terminals'

function makeMemoryStorage(): { store: Record<string, string>; storage: Storage } {
  const store: Record<string, string> = {}
  const storage = {
    get length() {
      return Object.keys(store).length
    },
    clear() {
      for (const k of Object.keys(store)) delete store[k]
    },
    getItem(k: string) {
      return Object.hasOwn(store, k) ? store[k]! : null
    },
    key(i: number) {
      return Object.keys(store)[i] ?? null
    },
    removeItem(k: string) {
      delete store[k]
    },
    setItem(k: string, v: string) {
      store[k] = String(v)
    },
  } as Storage
  return { store, storage }
}

describe('user terminals store', () => {
  beforeEach(() => {
    const { storage } = makeMemoryStorage()
    vi.stubGlobal('localStorage', storage)
    useUserTerminals.getState().clear()
    useTerminalSessions.getState().reset()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  test('freshShellId generates distinct non-"main" shell ids', () => {
    const ids = new Set<string>()
    for (let i = 0; i < 20; i++) {
      const id = freshShellId()
      expect(id).not.toBe('main')
      expect(id.length).toBeGreaterThan(0)
      ids.add(id)
    }
    expect(ids.size).toBe(20)
  })

  test('terminalName and terminalPath format the label and route', () => {
    expect(terminalName('mac-studio')).toBe('mac-studio terminal')
    expect(terminalName('  ')).toBe('This machine terminal')
    expect(terminalKey({ engine: 'node-1', shell: 'term-abc' })).toBe('node-1:term-abc')
    expect(
      terminalPath({ engine: 'node-1', shell: 'term-abc', name: 'mac-studio terminal' }),
    ).toBe('/terminal/node-1/term-abc?name=mac-studio%20terminal')
  })

  test('stores terminals newest-first, dedupes by engine+shell, and removes by engine+shell', () => {
    const a = { engine: 'e1', shell: 'term-1', name: 'box-a terminal', node: 'box-a' }
    const b = { engine: 'e1', shell: 'term-2', name: 'box-a terminal', node: 'box-a' }
    useUserTerminals.getState().add(a)
    useUserTerminals.getState().add(b)
    expect(useUserTerminals.getState().terminals).toEqual([b, a])

    // Re-adding the same engine+shell moves it to the front without duplicating.
    useUserTerminals.getState().add(a)
    expect(useUserTerminals.getState().terminals).toEqual([a, b])

    useTerminalSessions.getState().setSession('e1:term-1', 'sess-1')
    useTerminalSessions.getState().setSession('e1:term-2', 'sess-2')
    useUserTerminals.getState().remove('e1', 'term-1')
    expect(useUserTerminals.getState().terminals).toEqual([b])
    expect(useTerminalSessions.getState().byTerminal['e1:term-1']).toBeUndefined()
    expect(useTerminalSessions.getState().byTerminal['e1:term-2']?.session).toBe('sess-2')
  })
})

describe('persisted terminal sessions store', () => {
  let backing: Record<string, string>

  beforeEach(() => {
    const mem = makeMemoryStorage()
    backing = mem.store
    vi.stubGlobal('localStorage', mem.storage)
    useTerminalSessions.getState().reset()
  })

  afterEach(() => {
    vi.unstubAllGlobals()
  })

  test('persists session and collapsed across store re-hydrate with per-terminal isolation', () => {
    const k1 = terminalKey({ engine: 'xeus', shell: 'main' })
    const k2 = terminalKey({ engine: 'xeus', shell: 'term-2' })
    const k3 = terminalKey({ engine: 'atlas', shell: 'main' })

    useTerminalSessions.getState().setSession(k1, 's-xeus-1')
    useTerminalSessions.getState().setCollapsed(k1, true)
    useTerminalSessions.getState().setSession(k2, 's-xeus-2')

    // Simulate reload: wipe in-memory state without touching localStorage, then hydrate.
    useTerminalSessions.setState({ byTerminal: {} })
    expect(useTerminalSessions.getState().byTerminal[k1]).toBeUndefined()

    useTerminalSessions.getState().hydrate()
    expect(useTerminalSessions.getState().byTerminal[k1]).toEqual({ session: 's-xeus-1', collapsed: true })
    expect(useTerminalSessions.getState().byTerminal[k2]).toEqual({ session: 's-xeus-2', collapsed: false })
    expect(useTerminalSessions.getState().byTerminal[k3]).toBeUndefined()

    // Clearing session keeps collapsed; expanding removes default entry cleanly.
    useTerminalSessions.getState().setSession(k1, null)
    expect(useTerminalSessions.getState().byTerminal[k1]).toEqual({ session: null, collapsed: true })
    useTerminalSessions.getState().setCollapsed(k1, false)
    expect(useTerminalSessions.getState().byTerminal[k1]).toBeUndefined()
    expect(JSON.parse(backing[TERMINAL_SESSIONS_STORAGE_KEY] ?? '{}')[k1]).toBeUndefined()
  })

  test('handles corrupt or throwing localStorage without throwing', () => {
    backing[TERMINAL_SESSIONS_STORAGE_KEY] = '{not valid json'
    expect(() => useTerminalSessions.getState().hydrate()).not.toThrow()
    expect(useTerminalSessions.getState().byTerminal).toEqual({})

    backing[TERMINAL_SESSIONS_STORAGE_KEY] = JSON.stringify(['wrong-shape'])
    useTerminalSessions.getState().hydrate()
    expect(useTerminalSessions.getState().byTerminal).toEqual({})

    vi.stubGlobal('localStorage', {
      getItem: () => {
        throw new Error('storage blocked')
      },
      setItem: () => {
        throw new Error('quota exceeded')
      },
      removeItem: () => {
        throw new Error('storage blocked')
      },
    })
    expect(() => useTerminalSessions.getState().setSession('xeus:main', 's1')).not.toThrow()
    expect(useTerminalSessions.getState().byTerminal['xeus:main']).toEqual({ session: 's1', collapsed: false })
    expect(() => useTerminalSessions.getState().hydrate()).not.toThrow()
    expect(useTerminalSessions.getState().byTerminal).toEqual({})
    expect(() => useTerminalSessions.getState().reset()).not.toThrow()
  })

  test('caps persisted entries at 100 using LRU order', () => {
    for (let i = 0; i < 105; i++) {
      useTerminalSessions.getState().setSession(`eng:sh-${i}`, `sess-${i}`)
    }
    const keys = Object.keys(useTerminalSessions.getState().byTerminal)
    expect(keys).toHaveLength(100)
    expect(useTerminalSessions.getState().byTerminal['eng:sh-0']).toBeUndefined()
    expect(useTerminalSessions.getState().byTerminal['eng:sh-4']).toBeUndefined()
    expect(useTerminalSessions.getState().byTerminal['eng:sh-5']?.session).toBe('sess-5')
    expect(useTerminalSessions.getState().byTerminal['eng:sh-104']?.session).toBe('sess-104')

    // Touching sh-5 refreshes its recency so adding one more evicts sh-6 instead of sh-5.
    useTerminalSessions.getState().setCollapsed('eng:sh-5', true)
    useTerminalSessions.getState().setSession('eng:sh-105', 'sess-105')
    expect(Object.keys(useTerminalSessions.getState().byTerminal)).toHaveLength(100)
    expect(useTerminalSessions.getState().byTerminal['eng:sh-5']).toEqual({ session: 'sess-5', collapsed: true })
    expect(useTerminalSessions.getState().byTerminal['eng:sh-6']).toBeUndefined()
  })

  test('remove and reset clear entries and storage', () => {
    useTerminalSessions.getState().setSession('e1:s1', 'sess-1')
    useTerminalSessions.getState().setSession('e1:s2', 'sess-2')
    useTerminalSessions.getState().remove('e1:s1')
    expect(useTerminalSessions.getState().byTerminal['e1:s1']).toBeUndefined()
    expect(useTerminalSessions.getState().byTerminal['e1:s2']?.session).toBe('sess-2')

    useTerminalSessions.getState().reset()
    expect(useTerminalSessions.getState().byTerminal).toEqual({})
    expect(backing[TERMINAL_SESSIONS_STORAGE_KEY]).toBeUndefined()
  })
})
