// Settings › General › Appearance › Links › Open links in theuth's browser. Default off: a clicked http(s) link opens in
// the system browser. On: it opens in theuth's web view tile beside the chat (`lib/open-link.ts`).
//
// The engine owns the value (`open_links_in_tile_get` / `open_links_in_tile_set`: one owner-wide key, absent means off, no
// change event), so every device and engine of the owner agrees. localStorage stays the offline fallback and the first
// paint: the store is created from it, every change writes through, and an engine answer that differs wins and replaces
// it. No engine to ask (not connected, an older engine without the methods, a failed read) leaves the local value as it is.
//
//   - `bindLinkSettings(connection)` (`App`, per active engine) reads the value whenever the connection becomes usable and
//     on every reconnect, then again when the window gains focus or becomes visible, at most once per `FOCUS_REREAD_MS`
//     (there is no change event and no timer).
//   - `setInTile(on)` shows the new value at once, writes it through, and asks the engine; a refused or failed call puts
//     the old value back and leaves `error` for the Settings row to show.

import { create } from 'zustand'
import { ready, supports } from '@/rpc/discovery'
import type { ConnectionApi } from '@/store/connection'

export const OPEN_LINKS_IN_TILE_KEY = 'open-links-in-tile'

/** Both methods or no sync: an older engine keeps the setting on this device. */
export const LINK_SETTING_METHODS = ['open_links_in_tile_get', 'open_links_in_tile_set'] as const

/** The least time between two focus-triggered reads. */
export const FOCUS_REREAD_MS = 10_000

type LinkSettings = {
  /** Clicked http(s) links open in a web tile beside the chat (full screen on a phone). */
  inTile: boolean
  /** The engine's message for the last failed `setInTile`; cleared by the next change. */
  error: string | null
  setInTile(on: boolean): Promise<void>
  clearError(): void
}

// `globalThis.` so the module loads under vitest's node environment.
const remember = (on: boolean) => globalThis.localStorage?.setItem(OPEN_LINKS_IN_TILE_KEY, String(on))

export const useLinkSettings = create<LinkSettings>()((set, get) => ({
  inTile: globalThis.localStorage?.getItem(OPEN_LINKS_IN_TILE_KEY) === 'true',
  error: null,
  async setInTile(on) {
    const before = get().inTile
    const mine = ++rev
    remember(on)
    set({ inTile: on, error: null })
    const s = conn?.getState()
    if (!s?.api || !usable(s)) return
    try {
      const r = await s.api.open_links_in_tile_set(on)
      if (rev === mine) apply(r.open_links_in_tile)
    } catch (e) {
      if (rev !== mine) return
      remember(before)
      set({ inTile: before, error: e instanceof Error ? e.message : String(e) })
    }
  },
  clearError: () => set({ error: null }),
}))

type ConnState = ReturnType<ConnectionApi['getState']>

let conn: ConnectionApi | null = null
/** Bumped by every change: a read that started before one never lands over it. */
let rev = 0
let lastRead = Number.NEGATIVE_INFINITY
let reading: Promise<void> | undefined

/** The connection can carry a call and its engine has both methods. */
const usable = (s: ConnState) => s.state === 'open' && s.api !== null && ready(s.discovery) && supports(s.discovery, { methods: LINK_SETTING_METHODS })

/** Take the engine's word: the store and localStorage follow it. */
function apply(on: boolean): void {
  if (useLinkSettings.getState().inTile !== on) useLinkSettings.setState({ inTile: on })
  remember(on)
}

/** Bumped by every read: of two reads in flight the later one is the engine's last word. */
let readSeq = 0

/** `open_links_in_tile_get`; a focus read joins one in flight, a connect read (`fresh`) never does. A failure keeps the local value. */
function read(fresh: boolean): Promise<void> {
  const s = conn?.getState()
  if (!s?.api || !usable(s)) return Promise.resolve()
  if (reading && !fresh) return reading
  const at = rev
  const seq = ++readSeq
  lastRead = Date.now()
  const r: Promise<void> = s.api
    .open_links_in_tile_get()
    .then(
      (v) => {
        if (rev === at && readSeq === seq) apply(v.open_links_in_tile)
      },
      () => undefined,
    )
    .finally(() => {
      if (reading === r) reading = undefined
    })
  reading = r
  return r
}

/** Read the engine's value when `connection` is usable, on each reconnect, and (throttled) when the window returns. */
export function bindLinkSettings(connection: ConnectionApi): () => void {
  conn = connection
  lastRead = Number.NEGATIVE_INFINITY
  let was = false
  let generation: number | undefined
  const check = (s: ConnState) => {
    const ok = usable(s)
    const g = s.client?.generation
    if (ok && (!was || g !== generation)) void read(true)
    was = ok
    generation = g
  }
  const off = connection.subscribe(check)
  check(connection.getState())
  const back = () => {
    if (Date.now() - lastRead >= FOCUS_REREAD_MS) void read(false)
  }
  const visible = () => {
    if (document.visibilityState === 'visible') back()
  }
  window.addEventListener('focus', back)
  document.addEventListener('visibilitychange', visible)
  return () => {
    off()
    window.removeEventListener('focus', back)
    document.removeEventListener('visibilitychange', visible)
    if (conn === connection) conn = null
  }
}

/** Whether clicked links open in theuth's own browser (`openLink` reads the same store). */
export const useOpenLinksInTile = (): boolean => useLinkSettings((s) => s.inTile)
