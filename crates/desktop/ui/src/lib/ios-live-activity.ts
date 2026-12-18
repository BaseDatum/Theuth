// iOS audio Live Activity, the web view's half (owner ask 2026-12-18): while the app's audio session is
// in use, iOS shows theuth's icon in the Dynamic Island and a card on the Lock Screen instead of the grey
// speaker badge. `speech.ts` is the one place the web view takes and lets go of the session (its `Use`
// holders); every change of holders lands in `report`, which tells the native bridge
// (`src/ios_live_activity.rs` → `gen/apple/Sources/desktop/LiveAudioActivityBridge.swift`) which mode wins.
// The bridge decides start / update / end. Off iOS everything here is a no-op.

import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { isIos } from '@/lib/platform'

/** `speech.ts`'s holders (kept structural so this module does not import speech). */
export type AudioUse = 'speak' | 'dictate' | 'record' | 'talk'

/** What the activity says: `call` while a native CallKit call owns the session. */
export type ActivityMode = 'call' | AudioUse

/** Tauri event `ios_live_activity.rs` emits when the user presses Stop on the activity. */
export const LIVE_ACTIVITY_STOP_EVENT = 'ios-live-activity-stop'

/** Highest priority first; mirrors `LiveAudioMode.priority` on the Swift side. */
const ORDER: readonly AudioUse[] = ['talk', 'dictate', 'record', 'speak']

/** The mode the activity shows for these holders, `null` when nothing holds the session. */
export function activityMode(uses: ReadonlySet<AudioUse>, nativeCall: boolean): ActivityMode | null {
  if (nativeCall) return 'call'
  return ORDER.find((u) => uses.has(u)) ?? null
}

/** The chat a `/c/<id>` path shows (the route every holder but read-aloud and talk is started from). */
export function routeSession(pathname: string): string | null {
  const m = /^\/c\/([A-Za-z0-9_-]+)(?:[/?#]|$)/.exec(pathname)
  return m ? m[1] : null
}

export type Report = { mode: ActivityMode | null; session: string | null; title: string | null }

/**
 * What to send for the current holders. `owner` is the session a holder named itself (`talk`, `speak`), else
 * the chat on screen. A private session's title never leaves the page (51 §1); the native side also follows
 * the notification preview setting for what the Lock Screen may show.
 */
export function buildReport(input: {
  uses: ReadonlySet<AudioUse>
  nativeCall: boolean
  owners: ReadonlyMap<ActivityMode, string>
  pathname: string
  title: (session: string) => string | undefined
  isPrivate: (session: string) => boolean
}): Report {
  const mode = activityMode(input.uses, input.nativeCall)
  if (mode === null) return { mode: null, session: null, title: null }
  const session = input.owners.get(mode) ?? routeSession(input.pathname)
  const raw = session && !input.isPrivate(session) ? input.title(session)?.trim() : undefined
  return { mode, session, title: raw ? raw : null }
}

let last = ''

/** Send `r` to the bridge when it differs from the last report. Never throws; never waits. */
export function send(r: Report): void {
  if (!isIos()) return
  const key = JSON.stringify(r)
  if (key === last) return
  last = key
  void invoke('ios_live_activity_set', { mode: r.mode, session: r.session, title: r.title }).catch(() => {
    // Older native shell without the command, or Live Activities unavailable: the island stays as iOS draws it.
    last = ''
  })
}

/** Run when the user presses Stop on the activity: each live audio feature registers its own stop. */
const stoppers = new Set<() => void>()

/** Register `cb` for the activity's Stop button. Returns the unregister. */
export function onAudioStop(cb: () => void): () => void {
  stoppers.add(cb)
  return () => {
    stoppers.delete(cb)
  }
}

/** Run every registered stop; one failing does not keep the others from running. */
export function runStops(): void {
  for (const cb of [...stoppers]) {
    try {
      cb()
    } catch (e) {
      console.warn('live activity stop', e)
    }
  }
}

/** Listen for the native Stop button; once per app boot (`installSpeechListeners`). Returns the unsubscribe. */
export function installLiveActivityListener(): () => void {
  if (!isIos()) return () => {}
  let off: (() => void) | null = null
  let gone = false
  void listen(LIVE_ACTIVITY_STOP_EVENT, () => runStops())
    .then((un) => {
      if (gone) un()
      else off = un
    })
    .catch(() => {})
  return () => {
    gone = true
    off?.()
  }
}
