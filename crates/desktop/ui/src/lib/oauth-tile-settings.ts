// Settings › General › Appearance › Browser › Sign-ins open in theuth's browser.
// Default off: harness-started OAuth sign-ins (MCP server logins, provider sign-ins) open in the system browser.
// On: they open in theuth's own browser tile, sharing theuth's browser profile cookies.
//
// The engine owns the value (`browser_settings_get` / `browser_settings_set`: one owner-wide mesh-replicated key,
// absent means off, no change event), so every device and engine of the owner agrees. localStorage is the offline
// fallback and first paint: the store initializes from it, every change writes through, and an engine answer that
// differs wins and replaces it.

import { create } from 'zustand'
import { ready, supports } from '@/rpc/discovery'
import type { ConnectionApi } from '@/store/connection'

export const OAUTH_IN_TILE_KEY = 'oauth-in-tile'

/** Both methods or no sync: an older engine keeps the setting on this device. */
export const BROWSER_SETTING_METHODS = ['browser_settings_get', 'browser_settings_set'] as const

/** The least time between two focus-triggered reads. */
export const FOCUS_REREAD_MS = 10_000

type OauthTileSettings = {
  /** Harness-started OAuth sign-ins open in theuth's browser tile. */
  inTile: boolean
  /** The engine's message for the last failed `setInTile`; cleared by the next change. */
  error: string | null
  setInTile(on: boolean): Promise<void>
  clearError(): void
}

// `globalThis.` so the module loads under vitest's node environment.
const remember = (on: boolean) => globalThis.localStorage?.setItem(OAUTH_IN_TILE_KEY, String(on))

export const useOauthTileSettings = create<OauthTileSettings>()((set, get) => ({
  inTile: globalThis.localStorage?.getItem(OAUTH_IN_TILE_KEY) === 'true',
  error: null,
  async setInTile(on) {
    const before = get().inTile
    const mine = ++rev
    remember(on)
    set({ inTile: on, error: null })
    const s = conn?.getState()
    if (!s?.api || !usable(s)) return
    try {
      const r = await s.api.browser_settings_set(on)
      if (rev === mine) apply(r.oauth_in_tile)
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
const usable = (s: ConnState) =>
  s.state === 'open' && s.api !== null && ready(s.discovery) && supports(s.discovery, { methods: BROWSER_SETTING_METHODS })

/** Take the engine's word: the store and localStorage follow it. */
function apply(on: boolean): void {
  if (useOauthTileSettings.getState().inTile !== on) useOauthTileSettings.setState({ inTile: on })
  remember(on)
}

/** Bumped by every read: of two reads in flight the later one is the engine's last word. */
let readSeq = 0

/** `browser_settings_get`; a focus read joins one in flight, a connect read (`fresh`) never does. A failure keeps the local value. */
function read(fresh: boolean): Promise<void> {
  const s = conn?.getState()
  if (!s?.api || !usable(s)) return Promise.resolve()
  if (reading && !fresh) return reading
  const at = rev
  const seq = ++readSeq
  lastRead = Date.now()
  const r: Promise<void> = s.api
    .browser_settings_get()
    .then(
      (v) => {
        if (rev === at && readSeq === seq) apply(v.oauth_in_tile)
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
export function bindOauthTileSettings(connection: ConnectionApi): () => void {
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

/** Whether harness-started OAuth sign-ins open in theuth's own browser tile. */
export const useOauthInTile = (): boolean => useOauthTileSettings((s) => s.inTile)
