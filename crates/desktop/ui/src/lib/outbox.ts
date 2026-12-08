// A write made while the connection is down waits here and goes, in order, once it is open again (217: the status line
// and the in-UI indicators are the only connection signal; the screen never blocks). This is the failed-send path of
// `lib/drafts` (70 SEND-NEVER-LOSES: the draft stays flagged `unsent`, the row shows at once, a failure puts the text
// back with its Retry banner) generalised from "fail now, retry by hand" to "wait, then send": the composer holds its
// send here before the call (`holdSend`), and a few additive calls wait inside the client (`queueing`).
//
// In memory only: a webview reload while the connection is down drops what was waiting.

import { create } from 'zustand'
import { type ConnectionApi, connectionLost } from '@/store/connection'

/** One write waiting for the connection. `key`: the composer draft it came from (`''` = a new chat); `text`: what to show. */
export type Held = { id: string; key: string; text: string }

/** A held write was discarded before the connection came back. */
export class HeldCancelled extends Error {
  constructor() {
    super('Discarded before it was sent')
  }
}

type Waiter = { conn: ConnectionApi; resolve(): void; reject(e: Error): void }

export const useOutbox = create<{ held: Held[] }>()(() => ({ held: [] }))

const waiters = new Map<string, Waiter>()
const watching = new Map<ConnectionApi, () => void>()

const drop = (ids: string[]) => {
  for (const id of ids) waiters.delete(id)
  useOutbox.setState((s) => ({ held: s.held.filter((h) => !ids.includes(h.id)) }))
}

/** Release `conn`'s waiters in the order they were held. */
function release(conn: ConnectionApi): void {
  const mine = useOutbox.getState().held.filter((h) => waiters.get(h.id)?.conn === conn)
  const ready = mine.map((h) => waiters.get(h.id)!)
  drop(mine.map((h) => h.id))
  watching.get(conn)?.()
  watching.delete(conn)
  for (const w of ready) w.resolve()
}

/**
 * Hold a write until `conn` is open: `null` when it is open (or never was: a cold start fails as it always did) and the
 * caller sends now, else the entry and a promise that settles when it may go (resolved in held order) or is cancelled.
 */
export function hold(conn: ConnectionApi, entry: Pick<Held, 'key' | 'text'>): { id: string; ready: Promise<void> } | null {
  if (!connectionLost(conn.getState())) return null
  const id = crypto.randomUUID()
  const { promise, resolve, reject } = Promise.withResolvers<void>()
  waiters.set(id, { conn, resolve, reject })
  useOutbox.setState((s) => ({ held: [...s.held, { ...entry, id }] }))
  if (!watching.has(conn)) {
    watching.set(
      conn,
      conn.subscribe((s) => {
        if (s.state === 'open') release(conn)
      }),
    )
  }
  return { id, ready: promise }
}

/** Discard held writes by id: their promises reject with `HeldCancelled`. */
export function cancelHeld(ids: string[]): void {
  const gone = ids.flatMap((id) => (waiters.has(id) ? [waiters.get(id)!] : []))
  drop(ids)
  for (const w of gone) w.reject(new HeldCancelled())
}

/**
 * `p`, or `timeout()`'s error once `ms` of an open connection passed without it settling: the wait on a call's reply
 * ("returns once queued": longer means a socket the OS never closed). Time the connection is lost does not count: a
 * write held here (`hold`, `queueing`) has not been sent, so it cannot be late, and the hold stays its one owner. The
 * clock stops when the connection is lost and restarts in full when it is open again (the held call goes out then).
 */
export async function deadline<T>(conn: ConnectionApi, p: Promise<T>, ms: number, timeout: () => Error): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  let off = () => {}
  const late = new Promise<never>((_, reject) => {
    const sync = () => {
      if (connectionLost(conn.getState())) {
        clearTimeout(timer)
        timer = undefined
      } else if (timer === undefined) timer = setTimeout(() => reject(timeout()), ms)
    }
    sync()
    off = conn.subscribe(sync)
  })
  try {
    return await Promise.race([p, late])
  } finally {
    off()
    clearTimeout(timer)
  }
}

/** The held writes of one composer draft. */
export const heldOf = (held: readonly Held[], key: string): Held[] => held.filter((h) => h.key === key)

/** Calls that only add something and mean the same later: they wait for the connection instead of failing. Never a delete, a stop, a setting. */
export const QUEUED_METHODS: Readonly<Record<string, true>> = { task_create: true, task_note: true, new_session: true, create_session: true, send_input: true, steer: true }

/** `client` whose `QUEUED_METHODS` calls wait, in order, while `conn` is down (what `makeApi` wraps). */
export function queueing<C extends { call<T>(method: string, params: unknown[]): Promise<T> }>(conn: ConnectionApi, client: C): Pick<C, 'call'> {
  return {
    call: async <T>(method: string, params: unknown[]) => {
      const held = Object.hasOwn(QUEUED_METHODS, method) ? hold(conn, { key: `api:${method}`, text: method }) : null
      if (held) await held.ready
      return client.call<T>(method, params)
    },
  }
}
