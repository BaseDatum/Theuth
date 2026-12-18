// Every desktop shell has a daemon beside it (31 §7.7): the local row is listed, it is the default
// `active`, and `useNeedsPairing` never sends it to `/link`. A plain browser has none.
import { afterEach, expect, test, vi } from 'vitest'

vi.mock('./idb', () => ({ idbGet: () => Promise.resolve(undefined), idbPut: () => Promise.resolve() }))

const UA = {
  macos: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko)',
  linux: 'Mozilla/5.0 (X11; Linux aarch64) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15',
  windows: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36 Edg/130.0.0.0',
  iphone: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148',
  ipad: 'Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148',
}

/** A fresh module per shell: `LOCAL_NAME` and the hydration promise are computed once at import. */
async function load(ua: string, tauri = true, maxTouchPoints = 0) {
  vi.stubGlobal('window', tauri ? { __TAURI_INTERNALS__: {} } : {})
  vi.stubGlobal('navigator', { userAgent: ua, maxTouchPoints })
  vi.stubEnv('VITE_THEUTH_URL', undefined)
  vi.stubEnv('VITE_THEUTH_TOKEN', undefined)
  vi.resetModules()
  return import('./engines')
}

afterEach(() => {
  vi.unstubAllGlobals()
  vi.unstubAllEnvs()
})

test.each([
  ['macos', 0, 'This Mac'],
  ['linux', 0, 'This computer'],
  ['windows', 0, 'This PC'],
  ['iphone', 5, 'This iPhone'],
  ['ipad', 5, 'This iPad'],
  ['macos', 5, 'This iPad'],
] as const)('%s (touch=%d) shell: local engine, no pairing demanded, label %s', async (os, touch, label) => {
  const m = await load(UA[os], true, touch)
  expect(m.hasLocal()).toBe(true)
  expect(m.LOCAL_NAME).toBe(label)
  await m.hydrateEngines()
  const s = m.useEngines.getState()
  expect(s).toMatchObject({ hydrated: true, engines: [], active: m.LOCAL })
  // `useNeedsPairing` = hydrated && no engines && !hasLocal(): the last term keeps the pair screen away.
  expect(s.hydrated && s.engines.length === 0 && !m.hasLocal()).toBe(false)
})

test('browser without a dev daemon: no local row, pairing needed once hydrated empty', async () => {
  const m = await load(UA.linux, false)
  expect(m.hasLocal()).toBe(false)
  await m.hydrateEngines()
  const s = m.useEngines.getState()
  expect(s.hydrated && s.engines.length === 0 && !m.hasLocal()).toBe(true)
})

test('hydrate: rows persisted before 69 get kind engine; a mesh row keeps its kind and name', async () => {
  const old = { id: 'e1', name: 'Studio Mac', relayHost: 'relay.test', secure: true, pairedAt: 1, lastSeen: 1, order: 0 }
  const mesh = {
    ...old,
    id: 'm1',
    name: 'work hub',
    order: 1,
    kind: 'mesh',
    meshName: 'work',
    mlkemPub: 'mlkem-b64url-value',
    mldsaPub: 'mldsa-b64url-value',
  }
  vi.doMock('./idb', () => ({ idbGet: () => Promise.resolve({ harnesses: [old, mesh], active: 'm1' }), idbPut: () => Promise.resolve() }))
  try {
    const m = await load(UA.linux, false)
    await m.hydrateEngines()
    const s = m.useEngines.getState()
    expect(s.engines.map((h) => [h.id, h.kind, h.meshName, h.mlkemPub, h.mldsaPub])).toEqual([
      ['e1', 'engine', undefined, undefined, undefined],
      ['m1', 'mesh', 'work', 'mlkem-b64url-value', 'mldsa-b64url-value'],
    ])
    expect(s.active).toBe('m1')
    // `setMesh` refreshes the name from `mesh_status` and keeps the member count beside the row.
    s.setMesh('m1', 'work (renamed)', { online: 2, total: 3 })
    expect(m.useEngines.getState().engines[1]).toMatchObject({
      meshName: 'work (renamed)',
      mlkemPub: 'mlkem-b64url-value',
      mldsaPub: 'mldsa-b64url-value',
    })
    expect(m.useEngines.getState().members.m1).toEqual({ online: 2, total: 3 })
  } finally {
    vi.doUnmock('./idb')
  }
})

test('lastMesh tracks the last selected paired mesh across switches to LOCAL and clears on remove', async () => {
  const m = await load(UA.iphone, true, 5)
  const m1 = { id: 'm1', name: 'Main Hub', kind: 'mesh' as const, meshName: 'Main', relayHost: 'relay.test', secure: true, pairedAt: 1, lastSeen: 1, order: 0 }
  const m2 = { id: 'm2', name: 'Work Hub', kind: 'mesh' as const, meshName: 'Work', relayHost: 'relay.test', secure: true, pairedAt: 2, lastSeen: 2, order: 1 }
  const e1 = { id: 'e1', name: 'Studio', kind: 'engine' as const, relayHost: 'relay.test', secure: true, pairedAt: 3, lastSeen: 3, order: 2 }
  m.useEngines.getState().add(m1)
  m.useEngines.getState().add(m2)
  m.useEngines.getState().add(e1)

  expect(m.useEngines.getState().lastMesh).toBeNull()
  m.useEngines.getState().setActive('m2')
  expect(m.useEngines.getState().lastMesh).toBe('m2')

  // Switching to LOCAL ("This iPhone") or a plain engine preserves lastMesh.
  m.useEngines.getState().setActive(m.LOCAL)
  expect(m.useEngines.getState().active).toBe(m.LOCAL)
  expect(m.useEngines.getState().lastMesh).toBe('m2')
  m.useEngines.getState().setActive('e1')
  expect(m.useEngines.getState().lastMesh).toBe('m2')

  // Removing the remembered mesh clears lastMesh.
  m.useEngines.getState().remove('m2')
  expect(m.useEngines.getState().lastMesh).toBeNull()
})
