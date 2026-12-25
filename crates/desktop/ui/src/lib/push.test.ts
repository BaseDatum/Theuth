import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import type { Discovery } from '@/rpc/discovery'
import { RpcClient, RpcError } from '@/rpc/client'
import { LOCAL, type Engine, useEngines } from '@/link/engines'
import { dropScope, scope } from '@/store/engine-scope'
import type { Api } from '@/rpc/bindings/client'
import type { AttentionItem } from '@/rpc/bindings/method.roster.output'

const env = vi.hoisted(() => ({
  mobile: true,
  supported: true,
  permission: 'granted' as 'granted' | 'denied' | 'prompt' | 'unknown',
  idb: new Map<string, unknown>(),
  listeners: new Map<string, (e: { payload: unknown }) => void>(),
  callOrder: [] as string[],
}))

const mockInvoke = vi.hoisted(() =>
  vi.fn(async (cmd: string): Promise<unknown> => {
    env.callOrder.push(`invoke:${cmd}`)
    if (cmd === 'plugin:push|status') {
      return {
        supported: env.supported,
        permission: env.permission,
        registered: false,
        token: null,
      }
    }
    if (cmd === 'plugin:push|register') {
      return { family: 1, token: 'aa'.repeat(32), app: 'io.theuth.ios', sandbox: true }
    }
    return null
  }),
)

const mockListen = vi.hoisted(() =>
  vi.fn(async (event: string, cb: (e: { payload: unknown }) => void) => {
    env.callOrder.push(`listen:${event}`)
    env.listeners.set(event, cb)
    return () => {
      env.listeners.delete(event)
    }
  }),
)

vi.mock('@tauri-apps/api/core', () => ({ invoke: mockInvoke }))
vi.mock('@tauri-apps/api/event', () => ({ listen: mockListen }))
vi.mock('@/lib/platform', async (actual) => {
  const mod = await actual<typeof import('@/lib/platform')>()
  return {
    ...mod,
    isMobile: () => env.mobile,
  }
})
vi.mock('@/link/idb', () => ({
  idbGet: vi.fn(async (store: string, key: string) => env.idb.get(`${store}:${key}`)),
  idbPut: vi.fn(async (store: string, key: string, value: unknown) => {
    env.idb.set(`${store}:${key}`, value)
  }),
}))

import {
  type PushRegistration,
  _resetPushForTest,
  _setHiddenAtForTest,
  ensurePushListeners,
  hydratePushPrefs,
  installPushForegroundWatcher,
  primePush,
  pushHash,
  registerPushActionHandler,
  scanAndSwitchOnForeground,
  setPushEnabled,
  setPushTurns,
  syncEnginePush,
  usePush,
} from './push'

function discoveryWith(methods: readonly string[], phase: Discovery['phase'] = 'ready'): Discovery {
  return {
    phase,
    capabilities: null,
    unavailable: new Set(),
    document:
      phase === 'ready'
        ? ({
            methods: methods.map((name) => ({ name, params: [], result: { schema: {} } })),
            'x-theuth': { events: [], subscriptions: [] },
          } as never)
        : null,
  }
}

function fakeEngine(id: string, pairedAt = 1000): Engine {
  return {
    id,
    name: id,
    relayHost: 'relay.theuth.io',
    secure: true,
    pairedAt,
    lastSeen: 1000,
    order: 0,
    kind: 'mesh',
  }
}

function fakeAlertItem(at_ms: number | null): AttentionItem {
  return {
    id: 'item-1',
    title: 'Session 1',
    alert: at_ms === null ? null : { id: `item-1@${at_ms}`, class: 'needs_you', why: 'Approval needed', at_ms },
  } as unknown as AttentionItem
}

const REG_APNS: PushRegistration = {
  family: 1,
  token: 'aa'.repeat(32),
  app: 'io.theuth.ios',
  sandbox: true,
}

const REG_APNS_ROTATED: PushRegistration = {
  family: 1,
  token: 'bb'.repeat(32),
  app: 'io.theuth.ios',
  sandbox: true,
}

beforeEach(() => {
  env.mobile = true
  env.supported = true
  env.permission = 'granted'
  env.idb.clear()
  env.listeners.clear()
  env.callOrder.length = 0
  vi.clearAllMocks()
  _resetPushForTest()
  useEngines.setState({ engines: [], active: LOCAL, hydrated: true })
  dropScope('eng-a')
  dropScope('eng-b')
})

afterEach(() => {
  vi.useRealTimers()
  vi.unstubAllGlobals()
  dropScope('eng-a')
  dropScope('eng-b')
})

test('primePush installs push-token and push-tapped listeners, signals plugin:push|ready, checks plugin:push|status, then invokes plugin:push|register', async () => {
  await primePush()
  expect(env.callOrder).toEqual([
    'listen:push-token',
    'listen:push-tapped',
    'invoke:plugin:push|ready',
    'invoke:plugin:push|status',
    'invoke:plugin:push|register',
  ])
  expect(usePush.getState().reg).toEqual(REG_APNS)
})

test('primePush proceeds to plugin:push|register when status permission is prompt (plugin prompts natively)', async () => {
  env.permission = 'prompt'
  await primePush()
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|status')
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|register')
  expect(usePush.getState().reg).toEqual(REG_APNS)
})

test('primePush tolerates plugin:push|ready rejection on older shells and still registers', async () => {
  mockInvoke.mockImplementationOnce(async (cmd: string) => {
    env.callOrder.push(`invoke:${cmd}`)
    throw new Error('Command ready not found')
  })
  await primePush()
  expect(env.callOrder).toEqual([
    'listen:push-token',
    'listen:push-tapped',
    'invoke:plugin:push|ready',
    'invoke:plugin:push|status',
    'invoke:plugin:push|register',
  ])
  expect(usePush.getState().reg).toEqual(REG_APNS)
})

test('primePush coalesces concurrent calls onto one in-flight promise', async () => {
  let resolveReg!: (v: PushRegistration | null) => void
  const defaultImpl = mockInvoke.getMockImplementation()!
  try {
    mockInvoke.mockImplementation(async (cmd: string) => {
      env.callOrder.push(`invoke:${cmd}`)
      if (cmd === 'plugin:push|status') {
        return { supported: true, permission: 'granted', registered: false, token: null }
      }
      if (cmd === 'plugin:push|register') {
        return new Promise<PushRegistration | null>((resolve) => {
          resolveReg = resolve
        })
      }
      return null
    })

    const p1 = primePush()
    const p2 = primePush()
    expect(p1).toBe(p2)

    await vi.waitFor(() => expect(env.callOrder).toContain('invoke:plugin:push|register'))
    resolveReg(REG_APNS)
    await Promise.all([p1, p2])

    const registerCalls = mockInvoke.mock.calls.filter(([cmd]) => cmd === 'plugin:push|register')
    expect(registerCalls).toHaveLength(1)
    expect(usePush.getState().reg).toEqual(REG_APNS)

    // After completion, a subsequent call runs again (e.g., re-register after toggle).
    mockInvoke.mockImplementation(async (cmd: string) => {
      env.callOrder.push(`invoke:${cmd}`)
      if (cmd === 'plugin:push|status') {
        return { supported: true, permission: 'granted', registered: false, token: null }
      }
      return cmd === 'plugin:push|register' ? REG_APNS_ROTATED : null
    })
    await primePush()
    expect(usePush.getState().reg).toEqual(REG_APNS_ROTATED)
  } finally {
    mockInvoke.mockImplementation(defaultImpl)
  }
})

test('primePush is a no-op on desktop/web', async () => {
  env.mobile = false
  await primePush()
  expect(mockListen).not.toHaveBeenCalled()
  expect(mockInvoke).not.toHaveBeenCalled()
  expect(usePush.getState().reg).toBeUndefined()
})

test('primePush sets reg to null and skips register when plugin:push|status reports denied or unsupported', async () => {
  env.permission = 'denied'
  await primePush()
  expect(mockListen).toHaveBeenCalledTimes(2)
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|ready')
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|status')
  expect(mockInvoke).not.toHaveBeenCalledWith('plugin:push|register')
  expect(usePush.getState().reg).toBeNull()

  vi.clearAllMocks()
  usePush.setState({ reg: undefined })
  env.permission = 'granted'
  env.supported = false
  await primePush()
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|status')
  expect(mockInvoke).not.toHaveBeenCalledWith('plugin:push|register')
  expect(usePush.getState().reg).toBeNull()
})

test('primePush does not invoke register when user toggled notifications off', async () => {
  usePush.setState({ off: true })
  await primePush()
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|ready')
  expect(mockInvoke).not.toHaveBeenCalledWith('plugin:push|register')
})

test('syncEnginePush skips LOCAL and non-mobile, guards on discovery, deduplicates by hash, sends turns, and degrades on -32601', async () => {
  const call = vi.fn(async () => ({ enabled: true, relay_push: true }))
  const client = { call } as unknown as RpcClient
  const discOk = discoveryWith(['device_push_register'])
  const discOld = discoveryWith(['link_status'])

  usePush.setState({ reg: REG_APNS, off: false, turns: true })

  // LOCAL is always skipped.
  await syncEnginePush(LOCAL, client, discOk)
  expect(call).not.toHaveBeenCalled()

  // Non-mobile is always skipped.
  env.mobile = false
  await syncEnginePush('eng-a', client, discOk)
  expect(call).not.toHaveBeenCalled()
  env.mobile = true

  // Engine without device_push_register in discovery marks unsupported without calling RPC.
  await syncEnginePush('eng-old', client, discOld)
  expect(call).not.toHaveBeenCalled()
  expect(usePush.getState().states['eng-old']).toBe('unsupported')

  // Supported engine registers once with `turns: true` and persists hash.
  await syncEnginePush('eng-a', client, discOk)
  expect(call).toHaveBeenCalledTimes(1)
  expect(call).toHaveBeenCalledWith('device_push_register', [{ ...REG_APNS, turns: true }])
  expect(usePush.getState().states['eng-a']).toEqual({ enabled: true, relay_push: true })
  expect(usePush.getState().hashes['eng-a']).toBe(pushHash(false, REG_APNS, true))

  // Repeat with unchanged hash and known state is deduplicated.
  await syncEnginePush('eng-a', client, discOk)
  expect(call).toHaveBeenCalledTimes(1)

  // force=true re-sends even when hash matches.
  await syncEnginePush('eng-a', client, discOk, true)
  expect(call).toHaveBeenCalledTimes(2)

  // Legacy engine replying -32601 degrades silently to unsupported.
  const legacyClient = {
    call: vi.fn(async () => {
      throw new RpcError(-32601, 'Method not found')
    }),
  } as unknown as RpcClient
  await syncEnginePush('eng-legacy', legacyClient, discoveryWith([], 'legacy'))
  expect(usePush.getState().states['eng-legacy']).toBe('unsupported')
})

test('push-token rotation immediately re-syncs all open non-LOCAL scopes', async () => {
  const callA = vi.fn(async () => ({ enabled: true, relay_push: true }))
  const clientA = { call: callA } as unknown as RpcClient
  const discOk = discoveryWith(['device_push_register'])

  useEngines.setState({ engines: [fakeEngine('eng-a')], active: 'eng-a', hydrated: true })
  scope('eng-a').connection.setState({ client: clientA, state: 'open', discovery: discOk })

  await primePush()
  expect(callA).toHaveBeenCalledTimes(1)
  expect(callA).toHaveBeenLastCalledWith('device_push_register', [{ ...REG_APNS, turns: true }])

  // Token rotates via native event -> immediately updates open LinkTransport.
  env.listeners.get('push-token')?.({ payload: REG_APNS_ROTATED })
  await vi.waitFor(() => expect(callA).toHaveBeenCalledTimes(2))
  expect(callA).toHaveBeenLastCalledWith('device_push_register', [{ ...REG_APNS_ROTATED, turns: true }])
  expect(usePush.getState().reg).toEqual(REG_APNS_ROTATED)
})

test('setPushEnabled(false) unregisters and clears token on open engines; setPushEnabled(true) re-registers preserving turns', async () => {
  const callA = vi.fn(async () => ({ enabled: true, relay_push: true }))
  const clientA = { call: callA } as unknown as RpcClient
  const discOk = discoveryWith(['device_push_register'])

  useEngines.setState({ engines: [fakeEngine('eng-a')], active: 'eng-a', hydrated: true })
  scope('eng-a').connection.setState({ client: clientA, state: 'open', discovery: discOk })
  usePush.setState({ reg: REG_APNS, off: false, turns: false })

  await setPushEnabled(false)
  expect(usePush.getState().off).toBe(true)
  expect(usePush.getState().reg).toBeNull()
  expect(env.idb.get('identity:push:prefs')).toEqual({ off: true, turns: false })
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|unregister')
  expect(callA).toHaveBeenLastCalledWith('device_push_register', [null])

  await setPushEnabled(true)
  expect(usePush.getState().off).toBe(false)
  expect(env.idb.get('identity:push:prefs')).toEqual({ off: false, turns: false })
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|register')
  expect(callA).toHaveBeenLastCalledWith('device_push_register', [{ ...REG_APNS, turns: false }])
})

test('setPushTurns persists turns pref in push:prefs and re-registers all open engines with updated turns payload', async () => {
  const callA = vi.fn(async () => ({ enabled: true, relay_push: true }))
  const callB = vi.fn(async () => ({ enabled: true, relay_push: true }))
  const discOk = discoveryWith(['device_push_register'])

  useEngines.setState({ engines: [fakeEngine('eng-a'), fakeEngine('eng-b')], active: 'eng-a', hydrated: true })
  scope('eng-a').connection.setState({ client: { call: callA } as unknown as RpcClient, state: 'open', discovery: discOk })
  scope('eng-b').connection.setState({ client: { call: callB } as unknown as RpcClient, state: 'open', discovery: discOk })
  usePush.setState({
    reg: REG_APNS,
    off: false,
    turns: true,
    states: {
      'eng-a': { enabled: true, relay_push: true },
      'eng-b': { enabled: true, relay_push: true },
    },
    hashes: {
      'eng-a': pushHash(false, REG_APNS, true),
      'eng-b': pushHash(false, REG_APNS, true),
    },
  })

  await setPushTurns(false)
  expect(usePush.getState().turns).toBe(false)
  expect(env.idb.get('identity:push:prefs')).toEqual({ off: false, turns: false })
  expect(callA).toHaveBeenCalledWith('device_push_register', [{ ...REG_APNS, turns: false }])
  expect(callB).toHaveBeenCalledWith('device_push_register', [{ ...REG_APNS, turns: false }])

  await setPushTurns(true)
  expect(usePush.getState().turns).toBe(true)
  expect(env.idb.get('identity:push:prefs')).toEqual({ off: false, turns: true })
  expect(callA).toHaveBeenLastCalledWith('device_push_register', [{ ...REG_APNS, turns: true }])
  expect(callB).toHaveBeenLastCalledWith('device_push_register', [{ ...REG_APNS, turns: true }])
})

test('hydratePushPrefs restores off/turns flags and hashes from IDB and re-syncs open engines when off or turns=false', async () => {
  const callA = vi.fn(async () => ({ enabled: true, relay_push: true }))
  const clientA = { call: callA } as unknown as RpcClient
  const discOk = discoveryWith(['device_push_register'])

  useEngines.setState({ engines: [fakeEngine('eng-a')], active: 'eng-a', hydrated: true })
  scope('eng-a').connection.setState({ client: clientA, state: 'open', discovery: discOk })
  // Simulate an engine that registered before IDB prefs finished hydrating.
  usePush.setState({
    reg: REG_APNS,
    off: false,
    turns: true,
    states: { 'eng-a': { enabled: true, relay_push: true } },
    hashes: { 'eng-a': pushHash(false, REG_APNS, true) },
  })

  env.idb.set('identity:push:prefs', { off: false, turns: false })
  env.idb.set('identity:push:hashes', { 'eng-b': 'h1' })

  await hydratePushPrefs()
  expect(usePush.getState().off).toBe(false)
  expect(usePush.getState().turns).toBe(false)
  expect(usePush.getState().hashes['eng-b']).toBe('h1')
  await vi.waitFor(() => expect(callA).toHaveBeenCalledWith('device_push_register', [{ ...REG_APNS, turns: false }]))

  // Reset and check off: true unregisters open engines too.
  _resetPushForTest()
  callA.mockClear()
  usePush.setState({
    reg: REG_APNS,
    off: false,
    turns: true,
    states: { 'eng-a': { enabled: true, relay_push: true } },
    hashes: { 'eng-a': pushHash(false, REG_APNS, true) },
  })
  env.idb.set('identity:push:prefs', { off: true })
  await hydratePushPrefs()
  expect(usePush.getState().off).toBe(true)
  expect(usePush.getState().turns).toBe(true)
  await vi.waitFor(() => expect(callA).toHaveBeenCalledWith('device_push_register', [null]))
})

test('scanAndSwitchOnForeground switches from LOCAL when exactly one remote engine has a fresh alert, and stays put for 0 or >=2', async () => {
  const now = 1_000_000
  _setHiddenAtForTest(now - 20_000)

  const listA = vi.fn(async () => [fakeAlertItem(now - 10_000)])
  const listB = vi.fn(async () => [fakeAlertItem(now - 60_000)]) // stale: older than hiddenAt - 5_000
  const disc = discoveryWith(['attention_list'])

  useEngines.setState({
    engines: [fakeEngine('eng-a'), fakeEngine('eng-b')],
    active: LOCAL,
    hydrated: true,
  })
  scope('eng-a').connection.setState({ api: { attention_list: listA } as unknown as Api, state: 'open', discovery: disc })
  scope('eng-b').connection.setState({ api: { attention_list: listB } as unknown as Api, state: 'open', discovery: disc })

  // Exactly one engine (eng-a) has a fresh alert -> switches from LOCAL to eng-a.
  await scanAndSwitchOnForeground()
  expect(useEngines.getState().active).toBe('eng-a')

  // Now both engines have fresh alerts and active is LOCAL -> stays on LOCAL.
  useEngines.setState({ active: LOCAL })
  listB.mockResolvedValueOnce([fakeAlertItem(now - 2_000)])
  await scanAndSwitchOnForeground()
  expect(useEngines.getState().active).toBe(LOCAL)

  // Active is eng-a (no fresh alert), only eng-b has a fresh alert -> switches to eng-b.
  useEngines.setState({ active: 'eng-a' })
  listA.mockResolvedValueOnce([fakeAlertItem(null)])
  listB.mockResolvedValueOnce([fakeAlertItem(now - 1_000)])
  await scanAndSwitchOnForeground()
  expect(useEngines.getState().active).toBe('eng-b')

  // Zero fresh alerts -> stays put.
  listA.mockResolvedValueOnce([fakeAlertItem(null)])
  listB.mockResolvedValueOnce([fakeAlertItem(null)])
  await scanAndSwitchOnForeground()
  expect(useEngines.getState().active).toBe('eng-b')
})

test('push-tapped event triggers scanAndSwitchOnForeground; visibilitychange triggers only after >5s hidden gap', async () => {
  vi.useFakeTimers()
  vi.setSystemTime(500_000)

  const listA = vi.fn(async () => [fakeAlertItem(502_000)])
  const disc = discoveryWith(['attention_list'])
  useEngines.setState({ engines: [fakeEngine('eng-a')], active: LOCAL, hydrated: true })
  scope('eng-a').connection.setState({ api: { attention_list: listA } as unknown as Api, state: 'open', discovery: disc })

  let vis: DocumentVisibilityState = 'visible'
  const docListeners = new Set<() => void>()
  vi.stubGlobal('document', {
    get visibilityState() {
      return vis
    },
    addEventListener: (_: string, fn: () => void) => docListeners.add(fn),
    removeEventListener: (_: string, fn: () => void) => docListeners.delete(fn),
  })

  const off = installPushForegroundWatcher()

  // Short hidden gap (2s <= 5s): does NOT scan.
  vis = 'hidden'
  for (const fn of docListeners) fn()
  vi.advanceTimersByTime(2_000)
  vis = 'visible'
  for (const fn of docListeners) fn()
  expect(listA).not.toHaveBeenCalled()

  // Long hidden gap (6s > 5s): scans and switches to eng-a.
  vis = 'hidden'
  for (const fn of docListeners) fn()
  vi.advanceTimersByTime(6_000)
  vis = 'visible'
  for (const fn of docListeners) fn()
  await vi.waitFor(() => expect(useEngines.getState().active).toBe('eng-a'))

  // push-tapped triggers scan immediately regardless of gap.
  useEngines.setState({ active: LOCAL })
  listA.mockResolvedValueOnce([fakeAlertItem(509_000)])
  await primePush()
  env.listeners.get('push-tapped')?.({ payload: {} })
  await vi.waitFor(() => expect(useEngines.getState().active).toBe('eng-a'))

  off()
})

test('scanAndSwitchOnForeground preserves the registered push action handler across background resumes', async () => {
  const listA = vi.fn(async () => [fakeAlertItem(1_000_000)])
  const disc = discoveryWith(['attention_list'])
  useEngines.setState({ engines: [fakeEngine('eng-a')], active: 'eng-a', hydrated: true })
  scope('eng-a').connection.setState({ api: { attention_list: listA } as unknown as Api, state: 'open', discovery: disc })

  await primePush()
  const received = vi.fn()
  const unsub = registerPushActionHandler(received)

  // Returning from background triggers scanAndSwitchOnForeground().
  await scanAndSwitchOnForeground()

  // Subsequent push notification tap MUST still invoke the registered handler.
  env.listeners.get('push-tapped')?.({
    payload: {
      action: 'default',
      category: 'theuth.response_ready',
      session: 'sess-after-bg',
      engine: 'eng-a',
    },
  })
  expect(received).toHaveBeenCalledTimes(1)
  expect(received).toHaveBeenCalledWith({
    action: 'default',
    category: 'theuth.response_ready',
    session: 'sess-after-bg',
    engine: 'eng-a',
  })

  unsub()
})

test('scanAndSwitchOnForeground does not switch away from an engine just targeted by a push tap', async () => {
  const now = 2_000_000
  vi.useFakeTimers()
  vi.setSystemTime(now)
  _setHiddenAtForTest(now - 20_000)

  const listA = vi.fn(async () => [fakeAlertItem(now - 2_000)])
  const listB = vi.fn(async () => [fakeAlertItem(null)])
  const disc = discoveryWith(['attention_list'])
  useEngines.setState({
    engines: [fakeEngine('eng-a'), fakeEngine('eng-b')],
    active: 'eng-b',
    hydrated: true,
  })
  scope('eng-a').connection.setState({ api: { attention_list: listA } as unknown as Api, state: 'open', discovery: disc })
  scope('eng-b').connection.setState({ api: { attention_list: listB } as unknown as Api, state: 'open', discovery: disc })

  await primePush()
  const received = vi.fn()
  const unsub = registerPushActionHandler(received)

  // User tapped a notification explicitly targeting eng-b.
  env.listeners.get('push-tapped')?.({
    payload: {
      action: 'default',
      category: 'theuth.response_ready',
      session: 'sess-b',
      engine: 'eng-b',
    },
  })

  // Concurrent foreground visibility scan must NOT yank active engine back to eng-a.
  await scanAndSwitchOnForeground()
  expect(useEngines.getState().active).toBe('eng-b')

  unsub()
})

test('ensurePushListeners attaches push-tapped and signals plugin:push|ready even when notifications are toggled off', async () => {
  usePush.setState({ off: true })
  const received = vi.fn()
  const unsub = registerPushActionHandler(received)

  await ensurePushListeners()

  expect(mockListen).toHaveBeenCalledWith('push-token', expect.any(Function))
  expect(mockListen).toHaveBeenCalledWith('push-tapped', expect.any(Function))
  expect(mockInvoke).toHaveBeenCalledWith('plugin:push|ready')
  expect(mockInvoke).not.toHaveBeenCalledWith('plugin:push|register')

  env.listeners.get('push-tapped')?.({
    payload: {
      action: 'default',
      category: 'theuth.response_ready',
      session: 'sess-while-off',
      engine: 'eng-a',
    },
  })
  expect(received).toHaveBeenCalledTimes(1)
  expect(received).toHaveBeenCalledWith({
    action: 'default',
    category: 'theuth.response_ready',
    session: 'sess-while-off',
    engine: 'eng-a',
  })

  unsub()
})
