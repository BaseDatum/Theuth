// Settings › Voice › Microphone › Talk (76 TALK-UI-A A2; T-818): client-only talk cue & layout preferences, persisted like the theme.

import { create } from 'zustand'

const MODE_KEY = 'talk-cue'
const VOLUME_KEY = 'talk-cue-volume'
export const COMPOSER_COLLAPSED_KEY = 'talk-composer-collapsed'

/** Call audio cue level: Off, Minimal (sent + done + error), or Full (+ listening, thinking loop, ended). */
export type CueMode = 'off' | 'minimal' | 'full'

export const DEFAULT_CUE_MODE: CueMode = 'full'
export const DEFAULT_CUE_VOLUME_DB = 0
export const MIN_CUE_VOLUME_DB = -12
export const MAX_CUE_VOLUME_DB = 6

/** Parse persisted `talk-cue` value, migrating the legacy boolean switch. */
export function parseCueMode(raw: string | null | undefined): CueMode {
  if (raw === 'off' || raw === 'false') return 'off'
  if (raw === 'minimal') return 'minimal'
  return 'full'
}

/** Clamp a cue volume offset in dB to `[-12, 6]` whole decibels. */
export function clampCueVolumeDb(raw: unknown): number {
  const n = typeof raw === 'number' ? raw : typeof raw === 'string' && raw.trim() !== '' ? Number(raw) : Number.NaN
  if (!Number.isFinite(n)) return DEFAULT_CUE_VOLUME_DB
  return Math.max(MIN_CUE_VOLUME_DB, Math.min(MAX_CUE_VOLUME_DB, Math.round(n)))
}

/** Parse persisted phone Talk-mode composer collapsed state (default `false` = expanded). */
export function parseComposerCollapsed(raw: string | null | undefined): boolean {
  return raw === 'true'
}

function readKey(key: string): string | null | undefined {
  try {
    return globalThis.localStorage?.getItem(key)
  } catch {
    return undefined
  }
}

function writeKey(key: string, value: string): void {
  try {
    globalThis.localStorage?.setItem(key, value)
  } catch {
    // Ignore storage write errors (quota, private browsing).
  }
}

export type TalkSettings = {
  /** `talk.cue`: `'off' | 'minimal' | 'full'` (default `'full'`). */
  cueMode: CueMode
  /** Cue volume offset in dB relative to the default −14 dBFS peak (`-12..+6`, default `0`). */
  cueVolumeDb: number
  /** Phone layout: whether the inline Talk-mode composer is collapsed to a compact bottom bar (default `false`). */
  composerCollapsed: boolean
  setCueMode(mode: CueMode): void
  setCueVolumeDb(db: number): void
  setComposerCollapsed(collapsed: boolean): void
  toggleComposerCollapsed(): void
}

export const useTalkSettings = create<TalkSettings>()((set, get) => ({
  // `globalThis.` so the module loads under vitest's node environment.
  cueMode: parseCueMode(readKey(MODE_KEY)),
  cueVolumeDb: clampCueVolumeDb(readKey(VOLUME_KEY)),
  composerCollapsed: parseComposerCollapsed(readKey(COMPOSER_COLLAPSED_KEY)),
  setCueMode(mode) {
    writeKey(MODE_KEY, mode)
    set({ cueMode: mode })
  },
  setCueVolumeDb(db) {
    const clamped = clampCueVolumeDb(db)
    writeKey(VOLUME_KEY, String(clamped))
    set({ cueVolumeDb: clamped })
  },
  setComposerCollapsed(collapsed) {
    const next = Boolean(collapsed)
    writeKey(COMPOSER_COLLAPSED_KEY, String(next))
    set({ composerCollapsed: next })
  },
  toggleComposerCollapsed() {
    get().setComposerCollapsed(!get().composerCollapsed)
  },
}))

globalThis.addEventListener?.('storage', (e: StorageEvent) => {
  if (e.key === COMPOSER_COLLAPSED_KEY) {
    useTalkSettings.setState({ composerCollapsed: parseComposerCollapsed(e.newValue) })
  } else if (e.key === null) {
    useTalkSettings.setState({ composerCollapsed: false })
  }
})
