// Store tracking active whole-desktop viewer streams on the currently connected host engine.
// Seeded by `desktop_status(null, false)` and kept live by `computer.desktop-viewing@1`.
// Rendered in `DesktopViewingPill` (status bar + phone status line) and synced to the native tray.

import { create } from 'zustand'

export interface DesktopViewingState {
  /** Number of live whole-desktop streams currently viewing this host node. */
  activeViewers: number
  /** Canonical display IDs currently being streamed (e.g. `["display-1"]`). */
  displays: string[]
  setViewing: (activeViewers: number, displays: string[]) => void
  reset: () => void
}

export const useDesktopViewing = create<DesktopViewingState>((set) => ({
  activeViewers: 0,
  displays: [],
  setViewing: (activeViewers, displays) =>
    set({
      activeViewers: Math.max(0, activeViewers),
      displays: [...displays],
    }),
  reset: () => set({ activeViewers: 0, displays: [] }),
}))
