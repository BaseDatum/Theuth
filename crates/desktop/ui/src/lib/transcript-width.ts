// Global client-only preference for a 60% wider transcript reading column (1229 px vs 768 px).
// Shared across windows via localStorage + the `storage` event; the composer keeps its own 768 px cap.

import { create } from 'zustand'

const KEY = 'ui.transcript-wide'

export const TRANSCRIPT_MAX_WIDTH = 768
export const TRANSCRIPT_WIDE_MAX_WIDTH = 1229

type TranscriptWidthStore = {
  wide: boolean
  setWide(wide: boolean): void
  toggle(): void
}

const read = (raw: string | null | undefined): boolean => raw === 'true'

function readStored(): boolean {
  try {
    return read(globalThis.localStorage?.getItem(KEY))
  } catch {
    return false
  }
}

export const useTranscriptWidth = create<TranscriptWidthStore>()((set, get) => ({
  // `globalThis.` so the module loads under vitest's node environment.
  wide: readStored(),
  setWide(wide) {
    try {
      globalThis.localStorage?.setItem(KEY, String(wide))
    } catch {
      // Ignore storage write errors (quota, private browsing).
    }
    set({ wide })
  },
  toggle() {
    get().setWide(!get().wide)
  },
}))

// Another window (a popped session) toggled the width: follow it here too.
globalThis.addEventListener?.('storage', (e: StorageEvent) => {
  if (e.key === KEY) useTranscriptWidth.setState({ wide: read(e.newValue) })
})
