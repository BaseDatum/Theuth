import '../components/settings/test-dom'
import { createHash } from 'node:crypto'
import { act, createElement as h, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, describe, expect, test, vi } from 'vitest'
import { useConnection } from '@/store/connection'
import { Capability } from './capabilities'
import { RpcClient, type ConnState } from './client'
import { disconnected, supports, type Discovery, type DiscoveryDocument } from './discovery'
import { SUBSCRIPTIONS } from './bindings/client'

function makeTransport() {
  type T = ConstructorParameters<typeof RpcClient>[0]
  type StateCb = Parameters<T['onState']>[0]
  const msgListeners = new Set<(text: string) => void>()
  const stateListeners = new Set<StateCb>()
  const sent: string[] = []
  const transport: T = {
    async connect() {},
    send(text) {
      sent.push(text)
    },
    close() {},
    reset() {},
    onMessage(cb) {
      msgListeners.add(cb)
      return () => msgListeners.delete(cb)
    },
    onState(cb) {
      stateListeners.add(cb)
      return () => stateListeners.delete(cb)
    },
  }
  return {
    transport,
    sent,
    emitState(s: ConnState, why?: Parameters<StateCb>[1]) {
      for (const cb of stateListeners) cb(s, why)
    },
    emitMessage(obj: unknown) {
      const text = JSON.stringify(obj)
      for (const cb of msgListeners) cb(text)
    },
    emitRaw(text: string) {
      for (const cb of msgListeners) cb(text)
    },
  }
}

function makeDoc(): { doc: DiscoveryDocument; raw: string; hash: string } {
  const sub = SUBSCRIPTIONS.subscribe_topics
  const doc: DiscoveryDocument = {
    openrpc: '1.3.2',
    info: { title: 'theuth-test', version: '1.0.0' },
    methods: [
      { name: 'list_artifacts', params: [], result: { schema: true, 'x-theuth-receiverSchema': true } },
      { name: 'subscribe_topics', params: [{ name: 'topics', required: true, schema: { type: 'array' } }], result: { schema: { type: 'number' }, 'x-theuth-receiverSchema': true } },
      { name: sub.unsubscribe, params: [{ name: 'id', required: true, schema: { type: 'number' } }], result: { schema: { type: 'boolean' }, 'x-theuth-receiverSchema': true } },
    ],
    components: { schemas: {} },
    'x-theuth': {
      protocolVersion: { major: 1, minor: 0 },
      plugins: [],
      events: [{ topic: 'agent.events', version: 1, schema: true, receiverSchema: true }],
      subscriptions: [
        { subscribe: 'subscribe_topics', unsubscribe: sub.unsubscribe, notification: sub.notification, itemSchema: true, receiverSchema: true },
      ],
    },
  }
  const raw = JSON.stringify(doc)
  const hash = createHash('sha256').update(raw).digest('hex')
  return { doc, raw, hash }
}

afterEach(() => {
  useConnection.getState().setDiscovery(disconnected())
  document.body.innerHTML = ''
})

describe('Capability and discovery resilience across transient reconnects & legacy engines', () => {
  test('RpcClient preserves verified discovery document across transient disconnect/reconnect and clears it on close()', async () => {
    const t = makeTransport()
    const client = new RpcClient(t.transport)
    const { raw, hash } = makeDoc()
    const caps = { serverVersion: '1.0.0', protocolVersion: { major: 1, minor: 0 }, schemaHash: hash, plugins: [] }

    // Initial connect + discovery handshake
    t.emitState('open')
    expect(client.discovery.phase).toBe('discovering')
    const capReq = JSON.parse(t.sent.shift()!)
    expect(capReq.method).toBe('rpc.capabilities')
    t.emitMessage({ jsonrpc: '2.0', id: capReq.id, result: caps })

    await vi.waitFor(() => expect(t.sent.length).toBe(1))
    const discReq = JSON.parse(t.sent.shift()!)
    expect(discReq.method).toBe('rpc.discover')
    t.emitRaw(`{"jsonrpc":"2.0","id":${discReq.id},"result":${raw}}`)

    await vi.waitFor(() => expect(client.discovery.phase).toBe('ready'))
    expect(client.discovery.document).not.toBeNull()
    const firstDoc = client.discovery.document

    // Transient drop on same engine: phase becomes 'connecting', document stays preserved!
    t.emitState('reconnecting')
    expect(client.discovery.phase).toBe('connecting')
    expect(client.discovery.document).toBe(firstDoc)
    expect(supports(client.discovery, { methods: ['list_artifacts'] })).toBe(true)

    // Reopen on same engine: phase becomes 'discovering', document STILL preserved!
    t.emitState('open')
    expect(client.discovery.phase).toBe('discovering')
    expect(client.discovery.document).toBe(firstDoc)
    expect(supports(client.discovery, { methods: ['list_artifacts'] })).toBe(true)

    // Permanent close clears document.
    client.close()
    expect(client.discovery.phase).toBe('connecting')
    expect(client.discovery.document).toBeNull()
  })

  test('Capability stays mounted without flashing Unavailable during transient reconnect and never flashes Unavailable on initial connect', async () => {
    const { doc } = makeDoc()
    let mounts = 0
    let unmounts = 0
    function ArtifactsView() {
      useEffect(() => {
        mounts++
        return () => {
          unmounts++
        }
      }, [])
      return h('div', { 'data-testid': 'artifacts-view' }, 'Artifacts Ready')
    }

    const host = document.body.appendChild(document.createElement('div'))
    const root = createRoot(host)
    const req = { methods: ['list_artifacts'] as const }

    // 1. Cold connecting (document: null): must NOT flash Unavailable.
    useConnection.getState().setDiscovery(disconnected())
    await act(async () => root.render(h(Capability, { required: req, children: h(ArtifactsView) })))
    expect(host.textContent).not.toContain('Unavailable on this engine')
    expect(host.querySelector('[data-testid="artifacts-view"]')).toBeNull()

    // 2. Cold discovering (document: null): still must NOT flash Unavailable.
    await act(async () => useConnection.getState().setDiscovery({ ...disconnected(), phase: 'discovering' }))
    expect(host.textContent).not.toContain('Unavailable on this engine')

    // 3. Ready with verified document: mounts ArtifactsView.
    await act(async () =>
      useConnection.getState().setDiscovery({ phase: 'ready', capabilities: null, document: doc, unavailable: new Set() }),
    )
    expect(host.querySelector('[data-testid="artifacts-view"]')).not.toBeNull()
    expect(mounts).toBe(1)
    expect(unmounts).toBe(0)

    // 4. Transient disconnect (connecting) and reconnect (discovering) preserving document: stays mounted with zero flash!
    await act(async () =>
      useConnection.getState().setDiscovery({ phase: 'connecting', capabilities: null, document: doc, unavailable: new Set() }),
    )
    expect(host.querySelector('[data-testid="artifacts-view"]')).not.toBeNull()
    expect(host.textContent).not.toContain('Unavailable on this engine')
    expect(mounts).toBe(1)
    expect(unmounts).toBe(0)

    await act(async () =>
      useConnection.getState().setDiscovery({ phase: 'discovering', capabilities: null, document: doc, unavailable: new Set() }),
    )
    expect(host.querySelector('[data-testid="artifacts-view"]')).not.toBeNull()
    expect(host.textContent).not.toContain('Unavailable on this engine')
    expect(mounts).toBe(1)
    expect(unmounts).toBe(0)

    // 5. Ready with a document genuinely missing `list_artifacts`: shows Unavailable.
    const emptyDoc: DiscoveryDocument = { ...doc, methods: [] }
    await act(async () =>
      useConnection.getState().setDiscovery({ phase: 'ready', capabilities: null, document: emptyDoc, unavailable: new Set() }),
    )
    expect(host.querySelector('[data-testid="artifacts-view"]')).toBeNull()
    expect(host.textContent).toContain('Unavailable on this engine')

    await act(async () => root.unmount())
  })

  test('legacy discovery phase allows non-fields checks not in unavailable, rejects fields checks and unavailable methods', () => {
    const legacy: Discovery = {
      phase: 'legacy',
      capabilities: null,
      document: null,
      unavailable: new Set(['deleted_method']),
    }
    expect(supports(legacy, { methods: ['list_artifacts'] })).toBe(true)
    expect(supports(legacy, { methods: ['list_artifacts'], topics: ['agent.events@1'] })).toBe(true)
    expect(supports(legacy, { methods: ['deleted_method' as never] })).toBe(false)
    expect(supports(legacy, { fields: [{ method: 'ping', path: ['ok'] }] })).toBe(false)
  })
})
