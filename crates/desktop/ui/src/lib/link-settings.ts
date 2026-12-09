// Settings › General › Appearance › Links › Open links in theuth's browser: a client-only preference, persisted like the
// theme (localStorage of this device; it does not replicate to other devices or engines). Default off: a clicked
// http(s) link opens in the system browser. On: it opens in theuth's web view tile beside the chat (`lib/open-link.ts`).

import { create } from 'zustand'

export const OPEN_LINKS_IN_TILE_KEY = 'open-links-in-tile'

type LinkSettings = {
  /** Clicked http(s) links open in a web tile beside the chat (full screen on a phone). */
  inTile: boolean
  setInTile(on: boolean): void
}

export const useLinkSettings = create<LinkSettings>()((set) => ({
  // `globalThis.` so the module loads under vitest's node environment.
  inTile: globalThis.localStorage?.getItem(OPEN_LINKS_IN_TILE_KEY) === 'true',
  setInTile(on) {
    localStorage.setItem(OPEN_LINKS_IN_TILE_KEY, String(on))
    set({ inTile: on })
  },
}))

/** Whether clicked links open in theuth's own browser (`openLink` reads the same store). */
export const useOpenLinksInTile = (): boolean => useLinkSettings((s) => s.inTile)
