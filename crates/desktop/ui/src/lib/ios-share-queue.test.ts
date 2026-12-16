import { describe, expect, test, vi } from 'vitest'
import type { SessionSummary } from '@/rpc/bindings/method.agent.output'
import type { QueuedShareItem } from '@/lib/tauri'
import { RpcError } from '@/rpc/client'
import { disconnected, type Discovery } from '@/rpc/discovery'
import {
  buildTargetsSnapshot,
  composeSharedMessage,
  createShareQueueDrainer,
  deliverQueuedShareItem,
  type EngineHandle,
} from './ios-share-queue'

function makeDiscovery(methods: string[]): Discovery {
  return {
    phase: 'ready',
    capabilities: {
      serverVersion: '2.43.0',
      protocolVersion: { major: 1, minor: 0 },
      schemaHash: '0'.repeat(64),
      plugins: [{ name: 'agent' }],
    },
    document: {
      openrpc: '1.3.2',
      info: { title: 'theuth', version: '2.43.0' },
      methods: methods.map((name) => ({
        name,
        params: [],
        result: { schema: true, 'x-theuth-receiverSchema': true },
      })),
      components: { schemas: {} },
      'x-theuth': {
        protocolVersion: { major: 1, minor: 0 },
        plugins: ['agent'],
        events: [],
        subscriptions: [],
      },
    },
    unavailable: new Set(),
  }
}

const READY_WITH_DESKS: Discovery = makeDiscovery(['desk_open', 'list_sessions', 'put_attachment', 'send_input'])
const READY_NO_DESKS: Discovery = makeDiscovery(['list_sessions', 'put_attachment', 'send_input'])

function makeSession(overrides: Partial<SessionSummary> & { id: string }): SessionSummary {
  return {
    title: 'Untitled',
    created_at: '2026-12-15T10:00:00Z',
    updated_at: '2026-12-15T12:00:00Z',
    archived: false,
    parent: null,
    ...overrides,
  } as SessionSummary
}

function makeItem(overrides: Partial<QueuedShareItem> = {}): QueuedShareItem {
  return {
    version: 1,
    id: 'item-1',
    client_input_id: 'client-1',
    created_at_ms: 1765850000000,
    note: 'Save this for later',
    target: {
      id: 'desk:theuth',
      kind: 'desk',
      engine_id: 'eng-mac',
      session_id: 'sess-desk',
      desk_name: 'theuth',
      title: 'theuth',
      subtitle: 'Main chat',
    },
    payload: { urls: [], texts: [], files: [] },
    ...overrides,
  }
}

describe('composeSharedMessage', () => {
  test('formats URL with title as a markdown link beneath the note', () => {
    const body = composeSharedMessage(
      makeItem({
        note: 'add to the listing notebook',
        payload: {
          urls: [{ url: 'https://example.com/flat/1', title: '2BR [Sunny] Flat' }],
          texts: [],
          files: [],
        },
      }),
    )
    expect(body).toBe('add to the listing notebook\n\n[2BR \\[Sunny\\] Flat](https://example.com/flat/1)')
  })

  test('formats bare URL and inline text cleanly', () => {
    const body = composeSharedMessage(
      makeItem({
        note: 'remind me Friday',
        payload: {
          urls: [{ url: 'https://theuth.io' }],
          texts: ['Quote from Safari'],
          files: [],
        },
      }),
    )
    expect(body).toBe('remind me Friday\n\nhttps://theuth.io\n\nQuote from Safari')
  })

  test('allows empty text when files are attached and falls back only when completely empty', () => {
    expect(
      composeSharedMessage(
        makeItem({
          note: '',
          payload: {
            urls: [],
            texts: [],
            files: [{ stored_name: '01_pic.jpg', original_name: 'pic.jpg', ext: 'jpg', bytes: 100, is_image: true }],
          },
        }),
      ),
    ).toBe('')
    expect(composeSharedMessage(makeItem({ note: '   ' }))).toBe('Save this for later')
  })
})

describe('buildTargetsSnapshot', () => {
  test('defaults to theuth desk (Main chat) and deduplicates desk sessions from recent list', () => {
    const snap = buildTargetsSnapshot({
      activeEngineId: 'eng-mac',
      activeEngineName: 'Studio Mac',
      desks: [
        { id: 'sess-theuth', name: 'theuth', working: false },
        { id: 'sess-eng', name: 'eng-lead', working: true },
      ],
      sessions: [
        makeSession({ id: 'sess-theuth', title: 'theuth', updated_at: '2026-12-16T01:00:00Z' }),
        makeSession({ id: 'sess-old', title: 'Older chat', updated_at: '2026-12-14T01:00:00Z' }),
        makeSession({ id: 'sess-recent', title: 'Listing notebook', updated_at: '2026-12-15T20:00:00Z' }),
        makeSession({ id: 'sess-sub', title: 'Subagent', parent: 'sess-theuth', updated_at: '2026-12-16T01:30:00Z' }),
        makeSession({ id: 'sess-arch', title: 'Archived', archived: true, updated_at: '2026-12-16T01:30:00Z' }),
      ],
      now: new Date('2026-12-16T02:00:00Z'),
    })

    expect(snap.default_target_id).toBe('desk:theuth')
    expect(snap.engine_name).toBe('Studio Mac')
    expect(snap.targets.map((t) => t.id)).toEqual([
      'desk:theuth',
      'desk:eng-lead',
      'session:sess-recent',
      'session:sess-old',
      'new',
    ])
    expect(snap.targets[0]?.subtitle).toBe('Main chat')
  })

  test('falls back to most recent chat or new chat on a deskless iOS local engine', () => {
    const withRecent = buildTargetsSnapshot({
      activeEngineId: 'local',
      desks: [],
      sessions: [makeSession({ id: 's1', title: 'Daily notes' })],
      now: new Date('2026-12-16T02:00:00Z'),
    })
    expect(withRecent.default_target_id).toBe('session:s1')

    const empty = buildTargetsSnapshot({
      activeEngineId: 'local',
      desks: [],
      sessions: [],
      now: new Date('2026-12-16T02:00:00Z'),
    })
    expect(empty.default_target_id).toBe('new')
    expect(empty.targets).toHaveLength(1)
  })
})

describe('deliverQueuedShareItem & createShareQueueDrainer', () => {
  test('delivers URL, text, image, and PDF via put_attachment + idempotent send_input', async () => {
    const put_attachment = vi.fn(async (_b64: string, ext: string) => `/data/attachments/hash.${ext}`)
    const send_input = vi.fn(async (s: string | null) => s ?? 'new-sess')
    const desk_open = vi.fn(async () => 'sess-theuth-live')
    const list_sessions = vi.fn(async () => [])

    const item = makeItem({
      id: 'item-bundle',
      client_input_id: 'cid-bundle',
      note: 'Save this for later',
      payload: {
        urls: [{ url: 'https://example.com/spec', title: 'Spec' }],
        texts: ['Important paragraph'],
        files: [
          { stored_name: '01_photo.png', original_name: 'photo.png', ext: 'png', bytes: 8, is_image: true },
          { stored_name: '02_doc.pdf', original_name: 'doc.pdf', ext: 'pdf', bytes: 16, is_image: false },
        ],
      },
    })

    const outcome = await deliverQueuedShareItem(item, {
      activeEngineId: 'eng-mac',
      knownEngineIds: new Set(['eng-mac']),
      getEngine: () => ({
        id: 'eng-mac',
        open: true,
        api: { put_attachment, send_input, desk_open, list_sessions },
        discovery: READY_WITH_DESKS,
      }),
      readFileBase64: async (_id, name) => (name.endsWith('.png') ? 'UE5H' : 'UERG'),
    })

    expect(outcome).toEqual({
      status: 'delivered',
      engineId: 'eng-mac',
      sessionId: 'sess-theuth-live',
      targetTitle: 'theuth',
    })
    expect(desk_open).toHaveBeenCalledWith('theuth')
    expect(put_attachment).toHaveBeenNthCalledWith(1, 'UE5H', 'png')
    expect(put_attachment).toHaveBeenNthCalledWith(2, 'UERG', 'pdf')
    expect(send_input).toHaveBeenCalledWith(
      'sess-theuth-live',
      'Save this for later\n\n[Spec](https://example.com/spec)\n\nImportant paragraph',
      ['/data/attachments/hash.png', '/data/attachments/hash.pdf'],
      null,
      'cid-bundle',
    )
  })

  test('offline queueing: defers when unreachable, then drains and acks on next launch / reachability', async () => {
    let queue: QueuedShareItem[] = [
      makeItem({
        id: 'offline-1',
        client_input_id: 'cid-offline-1',
        note: 'remind me Friday',
        payload: { urls: [{ url: 'https://theuth.io/roadmap', title: 'Roadmap' }], texts: [], files: [] },
      }),
    ]
    let online = false

    const send_input = vi.fn(async (s: string | null) => s ?? 'new-sess')
    const desk_open = vi.fn(async () => 'sess-main')
    const put_attachment = vi.fn(async () => '/data/attachments/x')
    const list_sessions = vi.fn(async () => [])
    const ack = vi.fn(async (id: string) => {
      queue = queue.filter((q) => q.id !== id)
      return true
    })
    const onDelivered = vi.fn()

    const drainer = createShareQueueDrainer({
      list: async () => [...queue],
      ack,
      readFileBase64: async () => '',
      getActiveEngineId: () => 'eng-mac',
      getKnownEngineIds: () => new Set(['eng-mac']),
      getEngine: (): EngineHandle => ({
        id: 'eng-mac',
        open: online,
        api: online ? { put_attachment, send_input, desk_open, list_sessions } : null,
        discovery: online ? READY_WITH_DESKS : disconnected(),
      }),
      onDelivered,
    })

    // 1. Offline: drain leaves the item intact and un-acked.
    await drainer.drain()
    expect(ack).not.toHaveBeenCalled()
    expect(send_input).not.toHaveBeenCalled()
    expect(queue).toHaveLength(1)

    // 2. Engine becomes reachable (or next launch connects): drain delivers & acks.
    online = true
    await drainer.drain()
    expect(send_input).toHaveBeenCalledTimes(1)
    expect(send_input).toHaveBeenCalledWith(
      'sess-main',
      'remind me Friday\n\n[Roadmap](https://theuth.io/roadmap)',
      [],
      null,
      'cid-offline-1',
    )
    expect(ack).toHaveBeenCalledWith('offline-1')
    expect(queue).toHaveLength(0)
    expect(onDelivered).toHaveBeenCalledTimes(1)
  })

  test('falls back to a new chat if a previously chosen session was deleted while offline', async () => {
    const send_input = vi
      .fn()
      .mockRejectedValueOnce(new RpcError(-32004, 'session not found'))
      .mockResolvedValueOnce('sess-created')
    const item = makeItem({
      target: {
        id: 'session:gone',
        kind: 'session',
        engine_id: 'local',
        session_id: 'gone',
        title: 'Deleted chat',
      },
      payload: { urls: [], texts: ['Keep this'], files: [] },
    })

    const outcome = await deliverQueuedShareItem(item, {
      activeEngineId: 'local',
      knownEngineIds: new Set(['local']),
      getEngine: () => ({
        id: 'local',
        open: true,
        api: {
          put_attachment: vi.fn(),
          send_input,
          desk_open: vi.fn(),
          list_sessions: vi.fn(async () => []),
        },
        discovery: READY_NO_DESKS,
      }),
      readFileBase64: vi.fn(),
    })

    expect(outcome).toEqual({
      status: 'delivered',
      engineId: 'local',
      sessionId: 'sess-created',
      targetTitle: 'Deleted chat',
    })
    expect(send_input).toHaveBeenNthCalledWith(1, 'gone', 'Save this for later\n\nKeep this', [], null, 'client-1')
    expect(send_input).toHaveBeenNthCalledWith(2, null, 'Save this for later\n\nKeep this', [], null, 'client-1')
  })

  test('resolves fallback default target on deskless local engine via list_sessions', async () => {
    const send_input = vi.fn(async (s: string | null) => s ?? 'created')
    const list_sessions = vi.fn(async () => [
      makeSession({ id: 'older', updated_at: '2026-12-10T00:00:00Z' }),
      makeSession({ id: 'newest', updated_at: '2026-12-16T00:00:00Z' }),
    ])
    const item = makeItem({
      target: { id: 'default', kind: 'default', title: 'Main chat', subtitle: 'theuth' },
      payload: { urls: [{ url: 'https://example.com' }], texts: [], files: [] },
    })

    const outcome = await deliverQueuedShareItem(item, {
      activeEngineId: 'local',
      knownEngineIds: new Set(),
      getEngine: () => ({
        id: 'local',
        open: true,
        api: { put_attachment: vi.fn(), send_input, desk_open: vi.fn(), list_sessions },
        discovery: READY_NO_DESKS,
      }),
      readFileBase64: vi.fn(),
    })

    expect(outcome.status).toBe('delivered')
    expect(send_input).toHaveBeenCalledWith('newest', 'Save this for later\n\nhttps://example.com', [], null, 'client-1')
  })
})
