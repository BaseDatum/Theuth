import { describe, expect, it, vi } from 'vitest'
import {
  createMediaControlDispatcher,
  type ImageControlHandlers,
  type MediaControlTransport,
} from './controlBus'
import type { MediaControlReply, MediaControlRequest, MediaImageState } from './types'

function createMockTransport() {
  let listener: ((req: MediaControlRequest) => void) | null = null
  let resolvedListener: ((requestId: string) => void) | null = null
  const replies: Array<{ payload: MediaControlReply; session?: string | null }> = []
  const transport: MediaControlTransport = {
    subscribe: vi.fn((cb, onResolved) => {
      listener = cb
      resolvedListener = onResolved ?? null
      return () => {
        if (listener === cb) listener = null
        if (resolvedListener === onResolved) resolvedListener = null
      }
    }),
    reply: vi.fn((payload, session) => {
      replies.push({ payload, session })
    }),
  }
  return {
    transport,
    replies: new Proxy([] as MediaControlReply[], {
      get(_target, prop) {
        const list = replies.map((r) => r.payload)
        return Reflect.get(list, prop)
      },
    }),
    rawReplies: replies,
    emit: (req: MediaControlRequest) => listener?.(req),
    resolve: (requestId: string) => resolvedListener?.(requestId),
  }
}

function createSampleHandlers(): ImageControlHandlers {
  let index = 0
  let zoom = 1
  let comparePosition = 0.5
  let lightboxOpen = false

  return {
    open: vi.fn((nextIndex: number) => {
      index = nextIndex
      lightboxOpen = true
      return { index, count: 3, opened: true }
    }),
    compare: vi.fn((position: number) => {
      comparePosition = position
      return { position }
    }),
    zoom: vi.fn((factor: number) => {
      zoom = factor
      return { factor }
    }),
    snapshot: vi.fn(async () => ({
      path: '/tmp/attachments/snap.png',
      width: 800,
      height: 600,
    })),
    state: vi.fn((): MediaImageState => ({
      time_ms: 0,
      playing: false,
      rate: 1,
      loop: null,
      regions: [],
      annotations: [],
      index,
      count: 3,
      lightbox_open: lightboxOpen,
      zoom,
      compare_position: comparePosition,
    })),
  }
}

describe('MediaControlDispatcher', () => {
  it('routes open, compare, zoom, snapshot, and state actions and replies with media:reply', async () => {
    const { transport, replies } = createMockTransport()
    const dispatcher = createMediaControlDispatcher(transport)
    const handlers = createSampleHandlers()
    const unregister = dispatcher.register(['call_img_1', 'sha_img_1'], handlers)

    // open{index}
    await dispatcher.handleRequest({
      card: 'call_img_1',
      action: 'open',
      args: { index: 2 },
      request_id: 'req-1',
    })
    expect(handlers.open).toHaveBeenCalledWith(2)
    expect(replies[0]).toEqual({
      request_id: 'req-1',
      ok: true,
      result: { index: 2, count: 3, opened: true },
    })

    // compare{position} matched via artifact id alias
    await dispatcher.handleRequest({
      card: 'sha_img_1',
      action: 'compare',
      args: { position: 0.75 },
      request_id: 'req-2',
    })
    expect(handlers.compare).toHaveBeenCalledWith(0.75)
    expect(replies[1]).toEqual({
      request_id: 'req-2',
      ok: true,
      result: { position: 0.75 },
    })

    // zoom{factor}
    await dispatcher.handleRequest({
      card: 'call_img_1',
      action: 'zoom',
      args: { factor: 2.5 },
      request_id: 'req-3',
    })
    expect(handlers.zoom).toHaveBeenCalledWith(2.5)
    expect(replies[2]).toEqual({
      request_id: 'req-3',
      ok: true,
      result: { factor: 2.5 },
    })

    // snapshot{}
    await dispatcher.handleRequest({
      card: 'call_img_1',
      action: 'snapshot',
      args: {},
      request_id: 'req-4',
    })
    expect(replies[3]).toEqual({
      request_id: 'req-4',
      ok: true,
      result: { path: '/tmp/attachments/snap.png', width: 800, height: 600 },
    })

    // state{} reflects prior agent mutations
    await dispatcher.handleRequest({
      card: 'call_img_1',
      action: 'state',
      args: {},
      request_id: 'req-5',
    })
    expect(replies[4]).toEqual({
      request_id: 'req-5',
      ok: true,
      result: {
        time_ms: 0,
        playing: false,
        rate: 1,
        loop: null,
        regions: [],
        annotations: [],
        index: 2,
        count: 3,
        lightbox_open: true,
        zoom: 2.5,
        compare_position: 0.75,
      },
    })

    unregister()
    dispatcher.dispose()
  })

  it('ignores events targeting unregistered cards and deduplicates request_id', async () => {
    const { transport, replies, emit } = createMockTransport()
    const dispatcher = createMediaControlDispatcher(transport)
    const handlers = createSampleHandlers()
    dispatcher.register(['card-a'], handlers)

    // Unknown card -> ignored, no reply sent
    const resUnknown = await dispatcher.handleRequest({
      card: 'card-other',
      action: 'state',
      request_id: 'req-unknown',
    })
    expect(resUnknown).toBeNull()
    expect(replies).toHaveLength(0)

    // Transport emit + duplicate request_id
    emit({ card: 'card-a', action: 'zoom', args: { factor: 1.5 }, request_id: 'req-dup' })
    await Promise.resolve()
    await dispatcher.handleRequest({
      card: 'card-a',
      action: 'zoom',
      args: { factor: 3 },
      request_id: 'req-dup',
    })

    expect(handlers.zoom).toHaveBeenCalledTimes(1)
    expect(handlers.zoom).toHaveBeenCalledWith(1.5)
    expect(replies).toHaveLength(1)

    dispatcher.dispose()
  })

  it('returns ok:false with clear error on invalid arguments or unsupported actions', async () => {
    const { transport, replies } = createMockTransport()
    const dispatcher = createMediaControlDispatcher(transport)
    const handlers = createSampleHandlers()
    delete handlers.compare
    dispatcher.register(['card-single'], handlers)

    // compare on non-compare card
    await dispatcher.handleRequest({
      card: 'card-single',
      action: 'compare',
      args: { position: 0.5 },
      request_id: 'err-1',
    })
    expect(replies[0]).toMatchObject({ request_id: 'err-1', ok: false })
    expect(replies[0]!.error).toContain('compare')

    // zoom <= 0
    await dispatcher.handleRequest({
      card: 'card-single',
      action: 'zoom',
      args: { factor: 0 },
      request_id: 'err-2',
    })
    expect(replies[1]).toMatchObject({ request_id: 'err-2', ok: false })

    // negative index
    await dispatcher.handleRequest({
      card: 'card-single',
      action: 'open',
      args: { index: -1 },
      request_id: 'err-3',
    })
    expect(replies[2]).toMatchObject({ request_id: 'err-3', ok: false })

    // unknown action
    await dispatcher.handleRequest({
      card: 'card-single',
      action: 'play',
      request_id: 'err-4',
    })
    expect(replies[3]).toMatchObject({
      request_id: 'err-4',
      ok: false,
      error: 'Unsupported image control action "play"',
    })

    dispatcher.dispose()
  })

  it('validates compare position bounds 0..1', async () => {
    const { transport, replies } = createMockTransport()
    const dispatcher = createMediaControlDispatcher(transport)
    const handlers = createSampleHandlers()
    dispatcher.register(['card-cmp'], handlers)

    await dispatcher.handleRequest({
      card: 'card-cmp',
      action: 'compare',
      args: { position: 1.5 },
      request_id: 'cmp-oob',
    })
    expect(replies[0]).toMatchObject({ request_id: 'cmp-oob', ok: false })
    expect(handlers.compare).not.toHaveBeenCalled()

    dispatcher.dispose()
  })

  it('forwards session to reply transport and clears deduplication on resolve', async () => {
    const { transport, rawReplies, resolve } = createMockTransport()
    const dispatcher = createMediaControlDispatcher(transport)
    const handlers = createSampleHandlers()
    dispatcher.register(['card-s'], handlers)

    await dispatcher.handleRequest({
      card: 'card-s',
      session: 'sess-xyz',
      action: 'zoom',
      args: { factor: 2 },
      request_id: 'req-s1',
    })
    expect(rawReplies[0]).toEqual({
      payload: { request_id: 'req-s1', ok: true, result: { factor: 2 } },
      session: 'sess-xyz',
    })

    resolve('req-s1')
    await dispatcher.handleRequest({
      card: 'card-s',
      session: 'sess-xyz',
      action: 'zoom',
      args: { factor: 3 },
      request_id: 'req-s1',
    })
    expect(rawReplies).toHaveLength(2)

    dispatcher.dispose()
  })
})
