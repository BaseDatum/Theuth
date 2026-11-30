// Per-session client-only preference for a 60% wider transcript reading column (1229 px vs 768 px).
// Shared across windows and split panes showing the same session via localStorage + the `storage` event;
// different sessions stay independent (default: standard width). The composer keeps its own 768 px cap.

import { create } from 'zustand'

const KEY = 'ui.transcript-wide'

export const TRANSCRIPT_MAX_WIDTH = 768
export const TRANSCRIPT_WIDE_MAX_WIDTH = 1229

type WideBySession = Record<string, true>

type TranscriptWidthStore = {
  /** Session ids currently set to wide layout (absent = standard width). */
  by: WideBySession
  isWide(session: string): boolean
  setWide(session: string, wide: boolean): void
  toggle(session: string): void
}

/**
 * Parse the persisted per-session map. Legacy global values (`"true"` / `"false"`),
 * malformed JSON, non-objects, and non-`true` entries are ignored so nothing is applied globally.
 */
function read(raw: string | null | undefined): WideBySession {
  if (!raw) return {}
  try {
    const parsed: unknown = JSON.parse(raw)
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {}
    const out: WideBySession = {}
    for (const [k, v] of Object.entries(parsed)) {
      if (k && k !== '__proto__' && v === true) out[k] = true
    }
    return out
  } catch {
    return {}
  }
}

function readStored(): WideBySession {
  try {
    return read(globalThis.localStorage?.getItem(KEY))
  } catch {
    return {}
  }
}

export const useTranscriptWidth = create<TranscriptWidthStore>()((set, get) => ({
  // `globalThis.` so the module loads under vitest's node environment.
  by: readStored(),
  isWide(session) {
    return session !== '' && get().by[session] === true
  },
  setWide(session, wide) {
    if (!session) return
    const next: WideBySession = { ...get().by }
    if (wide) next[session] = true
    else delete next[session]
    try {
      globalThis.localStorage?.setItem(KEY, JSON.stringify(next))
    } catch {
      // Ignore storage write errors (quota, private browsing).
    }
    set({ by: next })
  },
  toggle(session) {
    if (!session) return
    get().setWide(session, get().by[session] !== true)
  },
}))

// Another window (a popped session) toggled a session's width: follow it here too.
globalThis.addEventListener?.('storage', (e: StorageEvent) => {
  if (e.key === KEY) useTranscriptWidth.setState({ by: read(e.newValue) })
  else if (e.key === null) useTranscriptWidth.setState({ by: {} })
})
