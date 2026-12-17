// Settings › Voice › Microphone › Talk (76 TALK-UI-A A2; T-818): client-only talk cue preferences, persisted like the theme.

import { create } from 'zustand'

const MODE_KEY = 'talk-cue'
const VOLUME_KEY = 'talk-cue-volume'

/** Call audio cue level: Off, Minimal (sent + done + error), or Full (+ listening, thinking loop, ended). */
export type CueMode = 'off' | 'minimal' | 'full'

export const DEFAULT_CUE_MODE: CueMode = 'full'
export const DEFAULT_CUE_VOLUME_DB = 0
export const MIN_CUE_VOLUME_DB = -12
export const MAX_CUE_VOLUME_DB = 6

/** Parse persisted `talk-cue` value, migrating the legacy boolean `'true'`/`'false'` switch. */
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

export type TalkSettings = {
  /** `talk.cue`: `'off' | 'minimal' | 'full'` (default `'full'`). */
  cueMode: CueMode
  /** Cue volume offset in dB relative to the default −14 dBFS peak (`-12..+6`, default `0`). */
  cueVolumeDb: number
  setCueMode(mode: CueMode): void
  setCueVolumeDb(db: number): void
}

export const useTalkSettings = create<TalkSettings>()((set) => ({
  // `globalThis.` so the module loads under vitest's node environment.
  cueMode: parseCueMode(globalThis.localStorage?.getItem(MODE_KEY)),
  cueVolumeDb: clampCueVolumeDb(globalThis.localStorage?.getItem(VOLUME_KEY)),
  setCueMode(mode) {
    globalThis.localStorage?.setItem(MODE_KEY, mode)
    set({ cueMode: mode })
  },
  setCueVolumeDb(db) {
    const clamped = clampCueVolumeDb(db)
    globalThis.localStorage?.setItem(VOLUME_KEY, String(clamped))
    set({ cueVolumeDb: clamped })
  },
}))
