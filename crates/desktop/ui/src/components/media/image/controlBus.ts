import { useEffect, useRef } from 'react'
import type { Api } from '@/rpc/bindings/client'
import type { MediaControlReply as WireMediaControlReply } from '@/rpc/bindings/method.artifact.input'
import { useConnection } from '@/store/connection'
import { onTopic } from '@/store/sessions'
import type { MediaControlReply, MediaControlRequest, MediaImageState } from './types'

export const MEDIA_CONTROL_EVENT = 'media:control'
export const MEDIA_REPLY_EVENT = 'media:reply'
export const MEDIA_CONTROL_TOPIC = 'media:control@1'
export const MEDIA_CONTROL_RESOLVED_TOPIC = 'media:control-resolved@1'

/** RPC topic names used when forwarding `media:control` over the engine event stream (Lane A emits `media:control@1`). */
const RPC_CONTROL_TOPICS = [MEDIA_CONTROL_TOPIC, 'media:control', 'media.control@1', 'artifact.media-control@1'] as const

export interface ImageControlHandlers {
  open: (index: number) => Promise<{ index: number; count: number; opened: boolean }> | { index: number; count: number; opened: boolean }
  compare?: (position: number) => Promise<{ position: number }> | { position: number }
  zoom: (factor: number) => Promise<{ factor: number }> | { factor: number }
  snapshot: () => Promise<{ path: string; width?: number; height?: number }> | { path: string; width?: number; height?: number }
  state: () => Promise<MediaImageState> | MediaImageState
}

export interface MediaControlTransport {
  subscribe(listener: (req: MediaControlRequest) => void, onResolved?: (requestId: string) => void): () => void
  reply(payload: MediaControlReply, session?: string | null): void | Promise<void>
}

export interface MediaControlDispatcher {
  register(cardIds: readonly string[], handlers: ImageControlHandlers): () => void
  handleRequest(req: MediaControlRequest): Promise<MediaControlReply | null>
  dispose(): void
}

function isMediaControlRequest(raw: unknown): raw is MediaControlRequest {
  if (typeof raw !== 'object' || raw === null) return false
  const r = raw as Record<string, unknown>
  return (
    typeof r.card === 'string' &&
    r.card.length > 0 &&
    typeof r.action === 'string' &&
    r.action.length > 0 &&
    typeof r.request_id === 'string' &&
    r.request_id.length > 0
  )
}

function parseFiniteNumber(value: unknown, field: string): number {
  const n = typeof value === 'number' ? value : typeof value === 'string' && value.trim() !== '' ? Number(value) : NaN
  if (!Number.isFinite(n)) {
    throw new Error(`Invalid or missing numeric "${field}" argument`)
  }
  return n
}

/**
 * Create a media:control dispatcher bound to a transport (injectable for vitest, or wired to the
 * live Tauri + RPC event channels in production).
 */
export function createMediaControlDispatcher(transport: MediaControlTransport): MediaControlDispatcher {
  const registry = new Map<string, ImageControlHandlers>()
  const handledRequests = new Set<string>()

  const handleRequest = async (req: MediaControlRequest): Promise<MediaControlReply | null> => {
    if (!isMediaControlRequest(req)) return null
    const handlers = registry.get(req.card)
    if (!handlers) return null
    if (handledRequests.has(req.request_id)) return null
    handledRequests.add(req.request_id)
    // Bound deduplication cache memory.
    if (handledRequests.size > 500) {
      const oldest = handledRequests.values().next().value
      if (oldest !== undefined) handledRequests.delete(oldest)
    }

    const args = req.args ?? {}
    let reply: MediaControlReply
    try {
      switch (req.action) {
        case 'open': {
          const index = Math.trunc(parseFiniteNumber(args.index, 'index'))
          if (index < 0) throw new Error(`Slide index must be >= 0 (got ${index})`)
          const result = await handlers.open(index)
          reply = { request_id: req.request_id, ok: true, result }
          break
        }
        case 'compare': {
          if (!handlers.compare) {
            throw new Error(`Card "${req.card}" does not support compare slider`)
          }
          const position = parseFiniteNumber(args.position, 'position')
          if (position < 0 || position > 1) {
            throw new Error(`compare position must be in 0..1 (got ${position})`)
          }
          const result = await handlers.compare(position)
          reply = { request_id: req.request_id, ok: true, result }
          break
        }
        case 'zoom': {
          const factor = parseFiniteNumber(args.factor, 'factor')
          if (factor <= 0) {
            throw new Error(`zoom factor must be > 0 (got ${factor})`)
          }
          const result = await handlers.zoom(factor)
          reply = { request_id: req.request_id, ok: true, result }
          break
        }
        case 'snapshot': {
          const result = await handlers.snapshot()
          reply = { request_id: req.request_id, ok: true, result }
          break
        }
        case 'state': {
          const result = await handlers.state()
          reply = { request_id: req.request_id, ok: true, result }
          break
        }
        default:
          reply = {
            request_id: req.request_id,
            ok: false,
            error: `Unsupported image control action "${req.action}"`,
          }
      }
    } catch (err) {
      reply = {
        request_id: req.request_id,
        ok: false,
        error: err instanceof Error ? err.message : String(err),
      }
    }

    await transport.reply(reply, req.session ?? null)
    return reply
  }

  let unsubscribeTransport: (() => void) | null = null

  const ensureSubscribed = () => {
    if (!unsubscribeTransport && registry.size > 0) {
      unsubscribeTransport = transport.subscribe(
        (req) => {
          void handleRequest(req)
        },
        (requestId) => {
          handledRequests.delete(requestId)
        },
      )
    }
  }

  const maybeUnsubscribe = () => {
    if (unsubscribeTransport && registry.size === 0) {
      unsubscribeTransport()
      unsubscribeTransport = null
    }
  }

  return {
    register(cardIds, handlers) {
      const ids = cardIds.filter((id) => typeof id === 'string' && id.length > 0)
      for (const id of ids) registry.set(id, handlers)
      ensureSubscribed()
      return () => {
        for (const id of ids) {
          if (registry.get(id) === handlers) registry.delete(id)
        }
        maybeUnsubscribe()
      }
    },
    handleRequest,
    dispose() {
      registry.clear()
      handledRequests.clear()
      if (unsubscribeTransport) {
        unsubscribeTransport()
        unsubscribeTransport = null
      }
    },
  }
}

type RawOnTopic = (topic: string, cb: (event: unknown) => void) => () => void
type LegacyMediaReplyApi = Partial<Api> & {
  media_reply?: (reply: MediaControlReply, session?: string | null) => Promise<unknown>
  answer_media_control?: (requestId: string, reply: MediaControlReply, session?: string | null) => Promise<unknown>
}

function isTauriWindow(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

/**
 * Production transport reusing the existing Rust<->UI event channels:
 * 1. Engine RPC event stream (`store/sessions` `onTopic` on `media:control@1` + `media:control-resolved@1`,
 *    replying via `api.media_control_reply(reply, session)`).
 * 2. Tauri event bus (`listen('media:control')` / `emit('media:reply')`) when inside the desktop shell.
 */
export const defaultMediaControlTransport: MediaControlTransport = {
  subscribe(listener, onResolved) {
    let active = true
    const cleanups: Array<() => void> = []

    const forward = (raw: unknown) => {
      if (!active) return
      if (isMediaControlRequest(raw)) {
        listener(raw)
        return
      }
      if (typeof raw === 'object' && raw !== null && 'payload' in raw) {
        const inner = (raw as { payload: unknown }).payload
        if (isMediaControlRequest(inner)) listener(inner)
      }
    }

    // 1. Existing engine RPC topic bus (`store/sessions.ts` — Lane A's `media:control@1`)
    const subscribeTopic = onTopic as unknown as RawOnTopic
    for (const topic of RPC_CONTROL_TOPICS) {
      cleanups.push(subscribeTopic(topic, forward))
    }
    if (onResolved) {
      cleanups.push(
        subscribeTopic(MEDIA_CONTROL_RESOLVED_TOPIC, (raw) => {
          if (!active || typeof raw !== 'object' || raw === null) return
          const id = (raw as { request_id?: unknown }).request_id
          if (typeof id === 'string' && id.length > 0) onResolved(id)
        }),
      )
    }

    // 2. Existing Tauri desktop event channel (`@tauri-apps/api/event`)
    if (isTauriWindow()) {
      void import('@tauri-apps/api/event')
        .then(({ listen }) => listen<MediaControlRequest>(MEDIA_CONTROL_EVENT, (ev) => forward(ev.payload)))
        .then((unlisten) => {
          if (active) cleanups.push(unlisten)
          else unlisten()
        })
        .catch(() => {})
    }

    return () => {
      active = false
      for (const off of cleanups) off()
    }
  },

  async reply(payload, session) {
    const tasks: Array<Promise<unknown>> = []

    const api = useConnection.getState().api as LegacyMediaReplyApi | null
    if (api && typeof api.media_control_reply === 'function') {
      const wireReply: WireMediaControlReply = {
        request_id: payload.request_id,
        ok: payload.ok,
        ...(payload.result !== undefined ? { result: payload.result } : {}),
        error: payload.error ?? null,
      }
      tasks.push(api.media_control_reply(wireReply, session ?? null).catch(() => undefined))
    } else if (typeof api?.media_reply === 'function') {
      tasks.push(api.media_reply(payload, session ?? null).catch(() => undefined))
    } else if (typeof api?.answer_media_control === 'function') {
      tasks.push(api.answer_media_control(payload.request_id, payload, session ?? null).catch(() => undefined))
    }

    if (isTauriWindow()) {
      tasks.push(
        import('@tauri-apps/api/event')
          .then(({ emit }) => emit(MEDIA_REPLY_EVENT, payload))
          .catch(() => undefined),
      )
    }

    await Promise.all(tasks)
  },
}

let sharedDispatcher: MediaControlDispatcher | null = null

export function getMediaControlDispatcher(): MediaControlDispatcher {
  if (!sharedDispatcher) {
    sharedDispatcher = createMediaControlDispatcher(defaultMediaControlTransport)
  }
  return sharedDispatcher
}

/**
 * Subscribe a mounted image card to `media:control` events matching any of `cardIds`
 * (typically `[artifact.call_id, artifact.id]`). Uses a ref so handler updates never churn subscriptions.
 */
export function useMediaImageControl(
  cardIds: readonly (string | undefined)[],
  handlers: ImageControlHandlers,
  dispatcher?: MediaControlDispatcher,
): void {
  const handlersRef = useRef(handlers)
  handlersRef.current = handlers

  const key = cardIds.filter((id): id is string => Boolean(id)).join('\0')

  useEffect(() => {
    const ids = key ? key.split('\0') : []
    if (ids.length === 0) return
    const target = dispatcher ?? getMediaControlDispatcher()
    const proxy: ImageControlHandlers = {
      open: (index) => handlersRef.current.open(index),
      get compare() {
        return handlersRef.current.compare
      },
      zoom: (factor) => handlersRef.current.zoom(factor),
      snapshot: () => handlersRef.current.snapshot(),
      state: () => handlersRef.current.state(),
    }
    return target.register(ids, proxy)
  }, [key, dispatcher])
}
