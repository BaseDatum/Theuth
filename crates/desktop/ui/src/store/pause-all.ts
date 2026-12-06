// The owner's master kill switch, as the client holds it: ONE state per engine behind every control (status bar, phone
// line, Settings row, chat banner), so flipping one updates the others and a flip from another engine shows at once.
//
// Truth is the engine's: `paused` changes only on a reply (`pause_all_get`, `pause_all_set`) or on `PauseAllChanged`,
// never optimistically, so a refused or failed set leaves the controls truthful. It is read on connect and on every
// reconnect (events lost while down), then kept live from the event. A read that fails leaves the state `unknown` (the
// default "not paused" is a guess, not the engine's word) until a reply or event: it retries by itself, backing off.

import { useEffect } from 'react'
import { type StoreApi, createStore, useStore } from 'zustand'
import type { Api } from '@/rpc/bindings/client'
import { RpcError } from '@/rpc/client'
import { ready, supports } from '@/rpc/discovery'
import type { ConnectionApi } from './connection'
import { active, useScope } from './engine-scope'
import { on } from './sessions'

/** `pause_all_get()` / `pause_all_set(paused)` reply, and the payload of `PauseAllChanged`. */
export type PauseAll = Awaited<ReturnType<Api['pause_all_get']>>

/** The events namespace `PauseAllChanged` rides, with the other agent events; the one place to change if the engine moves it. */
export const PAUSE_ALL_TOPIC = 'agent.events@1'

/** Both methods or no control: an older or remote engine shows nothing broken. */
export const PAUSE_ALL_METHODS = ['pause_all_get', 'pause_all_set'] as const

const METHOD_NOT_FOUND = -32601

/** Waits before the automatic re-reads of a failed `pause_all_get`; the last one repeats. */
export const RETRY_DELAYS_MS = [2_000, 5_000, 15_000] as const

type PauseAllState = {
  paused: boolean
  sinceMs: number | null
  setBy: string | null
  /** A `pause_all_set` is in flight. */
  pending: boolean
  /** The engine's message for the last failed read or set; cleared by the next success. */
  error: string | null
  /** A legacy engine answered `pause_all_get` with method-not-found: no control. */
  missing: boolean
  /** The last read failed and nothing (reply, event) has told the state since: `paused` is not to be trusted. */
  unknown: boolean
  /** A manual `retry()` read is in flight. */
  retrying: boolean
  /** Take the engine's word (a reply or an event). */
  apply(p: PauseAll): void
  set(paused: boolean): Promise<void>
  /** Forget the last failure (a control opening afresh does not show an old refusal). */
  clearError(): void
  /** Read `pause_all_get` again now (the "Retry" of the unknown state); a failure keeps it unknown. */
  retry(): Promise<void>
  /** Keep this store live (connect/reconnect reads, `PauseAllChanged`) until the returned release; shared by all readers. */
  retain(): () => void
}

export type PauseAllApi = StoreApi<PauseAllState>

type ConnState = ReturnType<ConnectionApi['getState']>

const message = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** The connection can carry a call and its engine has both methods. */
const usable = (s: ConnState) => s.state === 'open' && s.api !== null && ready(s.discovery) && supports(s.discovery, { methods: PAUSE_ALL_METHODS })

/** One engine's switch; `conn` is that engine's connection. */
export function createPauseAll(conn: ConnectionApi): PauseAllApi {
  // Bumped by every reply and event: a read that started before one never lands over it.
  let rev = 0
  let users = 0
  let stop: (() => void) | undefined
  let timer: ReturnType<typeof setTimeout> | undefined
  let attempt = 0
  let reading: Promise<void> | undefined

  const store: PauseAllApi = createStore<PauseAllState>()((set, get) => {
    const apply = (p: PauseAll) => {
      rev++
      forget()
      set({ paused: p.paused, sinceMs: p.paused ? p.since_ms : null, setBy: p.paused ? p.set_by : null, error: null, missing: false, unknown: false })
    }
    /** Stop the automatic retry and restart its backoff. */
    const forget = () => {
      clearTimeout(timer)
      timer = undefined
      attempt = 0
    }
    const readOnce = async (api: Api) => {
      const at = rev
      try {
        const p = await api.pause_all_get()
        if (rev === at) apply(p)
      } catch (e) {
        if (rev !== at) return // a reply or event answered meanwhile: the state is known
        if (e instanceof RpcError && e.code === METHOD_NOT_FOUND) {
          forget()
          set({ missing: true, unknown: false })
        } else {
          set({ unknown: true })
          schedule()
        }
      }
    }
    /** One `pause_all_get` at a time from `retry()`: it joins a read already in flight (reconnects always read afresh). */
    const read = (api: Api) => {
      const r = readOnce(api).finally(() => {
        if (reading === r) reading = undefined
      })
      reading = r
      return r
    }
    /** One automatic re-read after the next backoff step, while some control is mounted. */
    const schedule = () => {
      if (users === 0 || timer !== undefined) return
      timer = setTimeout(() => {
        timer = undefined
        const s = conn.getState()
        // Not connected: the reconnect reads again by itself.
        if (users > 0 && usable(s)) void read(s.api!)
      }, RETRY_DELAYS_MS[Math.min(attempt++, RETRY_DELAYS_MS.length - 1)])
    }
    const attach = () => {
      let was = false
      let generation: number | undefined
      const check = (s: ConnState) => {
        const ok = usable(s)
        const g = s.client?.generation
        if (ok && (!was || g !== generation)) {
          forget()
          void read(s.api!)
        }
        was = ok
        generation = g
      }
      const offConn = conn.subscribe(check)
      const offEvent = on(PAUSE_ALL_TOPIC, 'PauseAllChanged', (e) => {
        // Events are the active engine's; a store another machine's Settings tab holds reads, but is not fed.
        if (active().pauseAll === store) apply(e)
      })
      check(conn.getState())
      return () => {
        offConn()
        offEvent()
      }
    }
    return {
      paused: false,
      sinceMs: null,
      setBy: null,
      pending: false,
      error: null,
      missing: false,
      unknown: false,
      retrying: false,
      apply,
      async set(paused) {
        const api = conn.getState().api
        if (!api || get().pending) return
        set({ pending: true, error: null })
        // A reply that lands after a newer `PauseAllChanged` (another machine flipped in between) is the older word.
        const at = rev
        try {
          const p = await api.pause_all_set(paused)
          if (rev === at) apply(p)
        } catch (e) {
          set({ error: message(e) })
        } finally {
          set({ pending: false })
        }
      },
      clearError: () => set({ error: null }),
      async retry() {
        const s = conn.getState()
        if (reading) return reading
        if (get().retrying || !s.api || !usable(s)) return
        clearTimeout(timer)
        timer = undefined
        set({ retrying: true })
        try {
          await read(s.api)
        } finally {
          set({ retrying: false })
        }
      },
      retain() {
        if (users++ === 0) stop = attach()
        let released = false
        return () => {
          if (released) return
          released = true
          if (--users === 0) {
            stop?.()
            stop = undefined
            forget()
          }
        }
      },
    }
  })
  return store
}

export type PauseAllView = {
  /** The engine has the methods: every control hides when `false`. */
  available: boolean
  paused: boolean
  sinceMs: number | null
  setBy: string | null
  pending: boolean
  error: string | null
  /** The last read failed and nothing has answered since: show no state; the controls offer Retry and Pause, never Resume. */
  unknown: boolean
  /** A manual retry is reading. */
  retrying: boolean
  set(paused: boolean): Promise<void>
  clearError(): void
  retry(): Promise<void>
}

/** What every control reads and writes. Mounting one keeps the switch's state live for the enclosing engine. */
export function usePauseAll(): PauseAllView {
  const stores = useScope()
  const store = stores.pauseAll
  useEffect(() => store.getState().retain(), [store])
  const s = useStore(store)
  const supported = useStore(stores.connection, (c) => supports(c.discovery, { methods: PAUSE_ALL_METHODS }))
  return { available: supported && !s.missing, paused: s.paused, sinceMs: s.sinceMs, setBy: s.setBy, pending: s.pending, error: s.error, unknown: s.unknown, retrying: s.retrying, set: s.set, clearError: s.clearError, retry: s.retry }
}

/** "paused 14:59 from 333": when and where, for a tooltip. */
export function pausedWhen(p: Pick<PauseAllView, 'sinceMs' | 'setBy'>): string {
  const at = p.sinceMs === null ? '' : ` ${new Date(p.sinceMs).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', hour12: false })}`
  return `paused${at}${p.setBy ? ` from ${p.setBy}` : ''}`
}
