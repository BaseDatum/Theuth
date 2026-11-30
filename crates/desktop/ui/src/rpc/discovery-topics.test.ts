import { describe, expect, test, vi } from 'vitest'
import { SUBSCRIPTIONS, TOPICS, type TopicKey } from '@/rpc/bindings/client'
import {
  disconnected,
  supports,
  supportsTopic,
  type Discovery,
  type DiscoveryDocument,
} from './discovery'
import { readLegacy, readTopic } from './topics'

function makeDocument(opts?: {
  extraMethods?: number
  extraEvents?: number
  omitUnsubscribe?: boolean
  badNotification?: boolean
}): DiscoveryDocument {
  const extraMethods = opts?.extraMethods ?? 800
  const extraEvents = opts?.extraEvents ?? 85
  const sub = SUBSCRIPTIONS.subscribe_topics
  const methods: DiscoveryDocument['methods'] = [
    {
      name: 'subscribe_topics',
      params: [{ name: 'topics', required: true, schema: { type: 'array' } }],
      result: { schema: { type: 'number' }, 'x-theuth-receiverSchema': true },
    },
    ...(opts?.omitUnsubscribe
      ? []
      : [
          {
            name: sub.unsubscribe,
            params: [{ name: 'id', required: true, schema: { type: 'number' } }],
            result: { schema: { type: 'boolean' }, 'x-theuth-receiverSchema': true },
          },
        ]),
    {
      name: 'ping',
      params: [
        {
          name: 'payload',
          required: false,
          schema: {
            type: 'object',
            properties: {
              mode: { type: 'string', enum: ['fast', 'full'] },
            },
          },
        },
      ],
      result: {
        schema: {
          type: 'object',
          properties: {
            ok: { type: 'boolean' },
          },
        },
        'x-theuth-receiverSchema': true,
      },
    },
  ]
  for (let i = 0; i < extraMethods; i++) {
    methods.push({
      name: `synthetic.method_${i}`,
      params: [],
      result: { schema: true, 'x-theuth-receiverSchema': true },
    })
  }

  const events: DiscoveryDocument['x-theuth']['events'] = [
    { topic: 'agent.events', version: 1, schema: true, receiverSchema: true },
    { topic: 'tools.jobs', version: 1, schema: true, receiverSchema: true },
  ]
  for (let i = 0; i < extraEvents; i++) {
    events.push({
      topic: `synthetic.topic_${i}`,
      version: 1,
      schema: true,
      receiverSchema: true,
    })
  }

  return {
    openrpc: '1.3.2',
    info: { title: 'theuth-test', version: '1.0.0' },
    methods,
    components: { schemas: {} },
    'x-theuth': {
      protocolVersion: { major: 1, minor: 0 },
      plugins: [],
      events,
      subscriptions: [
        {
          subscribe: 'subscribe_topics',
          unsubscribe: sub.unsubscribe,
          notification: opts?.badNotification ? 'wrong.notification' : sub.notification,
          itemSchema: true,
          receiverSchema: true,
        },
      ],
    },
  }
}

function makeDiscovery(
  doc: DiscoveryDocument | null,
  overrides?: Partial<Discovery>,
): Discovery {
  return {
    phase: 'ready',
    capabilities: null,
    document: doc,
    unavailable: new Set(),
    ...overrides,
  }
}

describe('discovery indexed O(1) lookup', () => {
  test('supportsTopic and supports match topics and methods across a large document', () => {
    const d = makeDiscovery(makeDocument())
    expect(supportsTopic(d, 'agent.events@1')).toBe(true)
    expect(supportsTopic(d, 'tools.jobs@1')).toBe(true)
    expect(supportsTopic(d, 'missing.topic@1' as TopicKey)).toBe(false)

    expect(supports(d, { topics: ['agent.events@1', 'tools.jobs@1'] })).toBe(true)
    expect(supports(d, { topics: ['agent.events@1', 'missing.topic@1' as TopicKey] })).toBe(false)
    expect(supports(d, { methods: ['ping', 'subscribe_topics'] })).toBe(true)
    expect(supports(d, { methods: ['ping', 'nonexistent' as never] })).toBe(false)
  })

  test('unavailable subscribe_topics, unsubscribe method, or mismatched subscription rejects topic support', () => {
    const sub = SUBSCRIPTIONS.subscribe_topics
    const doc = makeDocument()

    const unavailSub = makeDiscovery(doc, { unavailable: new Set(['subscribe_topics']) })
    expect(supportsTopic(unavailSub, 'agent.events@1')).toBe(false)
    expect(supports(unavailSub, { topics: ['agent.events@1'] })).toBe(false)

    const unavailUnsub = makeDiscovery(doc, { unavailable: new Set([sub.unsubscribe]) })
    expect(supportsTopic(unavailUnsub, 'agent.events@1')).toBe(false)
    expect(supports(unavailUnsub, { topics: ['agent.events@1'] })).toBe(false)

    const omittedUnsub = makeDiscovery(makeDocument({ omitUnsubscribe: true }))
    expect(supportsTopic(omittedUnsub, 'agent.events@1')).toBe(false)

    const badNotif = makeDiscovery(makeDocument({ badNotification: true }))
    expect(supportsTopic(badNotif, 'agent.events@1')).toBe(false)
  })

  test('non-ready or document-less discovery always returns false', () => {
    const disc = disconnected()
    expect(supportsTopic(disc, 'agent.events@1')).toBe(false)
    expect(supports(disc, { topics: ['agent.events@1'] })).toBe(false)

    const connecting = makeDiscovery(makeDocument(), { phase: 'connecting' })
    expect(supportsTopic(connecting, 'agent.events@1')).toBe(false)

    const noDoc = makeDiscovery(null)
    expect(supportsTopic(noDoc, 'agent.events@1')).toBe(false)
  })

  test('field requirements resolve through indexed method map', () => {
    const d = makeDiscovery(makeDocument())
    expect(
      supports(d, {
        fields: [
          { method: 'ping', parameter: 'payload', path: ['mode'], value: 'fast' },
          { method: 'ping', path: ['ok'] },
        ],
      }),
    ).toBe(true)
    expect(
      supports(d, {
        fields: [{ method: 'ping', parameter: 'payload', path: ['mode'], value: 'invalid' }],
      }),
    ).toBe(false)
  })

  test('repeated hot-path lookups hit WeakMap index without mutating results', () => {
    const d = makeDiscovery(makeDocument({ extraMethods: 800, extraEvents: 85 }))
    let hits = 0
    for (let i = 0; i < 5_000; i++) {
      if (supportsTopic(d, 'agent.events@1')) hits++
    }
    expect(hits).toBe(5_000)
  })
})

describe('topics zero-allocation structural validation', () => {
  test('readTopic accepts valid known tagged topic envelopes without calling malformed', () => {
    const malformed = vi.fn()
    const parsed = readTopic(
      {
        topic: 'agent.events',
        version: 1,
        event: { type: 'TextDelta', session: 's1', text: 'hello' },
      },
      malformed,
    )
    expect(malformed).not.toHaveBeenCalled()
    expect(parsed).toEqual({
      key: 'agent.events@1',
      event: { type: 'TextDelta', session: 's1', text: 'hello' },
    })
  })

  test('readTopic ignores unknown topics and unknown variants silently (forward compatibility)', () => {
    const malformed = vi.fn()
    expect(
      readTopic({ topic: 'future.unknown', version: 1, event: null }, malformed),
    ).toBeUndefined()
    expect(
      readTopic(
        { topic: 'agent.events', version: 1, event: { type: 'FutureUnknownVariant' } },
        malformed,
      ),
    ).toBeUndefined()
    expect(malformed).not.toHaveBeenCalled()
  })

  test('readTopic rejects malformed envelopes and invokes malformed callback', () => {
    const badInputs: unknown[] = [
      null,
      undefined,
      'str',
      42,
      [],
      { topic: 123, version: 1, event: {} },
      { topic: 'agent.events', version: 0, event: { type: 'TextDelta' } },
      { topic: 'agent.events', version: -1, event: { type: 'TextDelta' } },
      { topic: 'agent.events', version: 1.5, event: { type: 'TextDelta' } },
      { topic: 'agent.events', version: '1', event: { type: 'TextDelta' } },
      { topic: 'agent.events', version: 1, event: null },
      { topic: 'agent.events', version: 1, event: [] },
      { topic: 'agent.events', version: 1, event: { type: 42 } },
      { topic: 'agent.events', version: 1, event: {} },
    ]
    for (const input of badInputs) {
      const malformed = vi.fn()
      expect(readTopic(input, malformed)).toBeUndefined()
      expect(malformed).toHaveBeenCalledTimes(1)
    }
  })

  test('readLegacy routes unambiguous variants and rejects non-objects or missing type', () => {
    const malformed = vi.fn()
    expect(readLegacy(null, malformed)).toBeUndefined()
    expect(readLegacy([], malformed)).toBeUndefined()
    expect(readLegacy({}, malformed)).toBeUndefined()
    expect(malformed).toHaveBeenCalledTimes(3)

    // Pick a known unambiguous variant from agent.events@1
    const agentVariants = TOPICS['agent.events@1']
    expect(agentVariants).toContain('TextDelta')

    const okMalformed = vi.fn()
    const res = readLegacy({ type: 'TextDelta', session: 's1', text: 'hi' }, okMalformed)
    expect(okMalformed).not.toHaveBeenCalled()
    expect(res).toEqual({
      key: 'agent.events@1',
      event: { type: 'TextDelta', session: 's1', text: 'hi' },
    })

    // Unknown legacy type is ignored silently (not malformed)
    expect(readLegacy({ type: 'CompletelyUnknownLegacyType' }, okMalformed)).toBeUndefined()
    expect(okMalformed).not.toHaveBeenCalled()
  })
})
