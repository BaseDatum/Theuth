// The update window: from the press on "Update" until the node answers again on the new version (or the window runs out),
// the node is expected to go away and come back. While a window is open for the engine this device talks to, the
// disconnect surfaces (status line, chat banner, link failure, startup card) stay quiet: a restart is not an error.
// Global (not per engine scope): the window outlives the engine's socket. Open windows survive a webview reload.

import { create } from 'zustand'

/** How long a node may take to come back before the row says "No word since …" (the `ui.node-update-window-min` setting overrides). */
export const DEFAULT_WINDOW_MIN = 10
export const WINDOW_SETTING = 'ui.node-update-window-min'
const MIN_WINDOW_MIN = 1
const MAX_WINDOW_MIN = 120
/** A finished window (rejoined, failed) stays readable this long. */
export const RESULT_TTL_MS = 5 * 60_000
const STORAGE_KEY = 'ui.node-update-windows'

/** The window length in ms: the setting if it is a number in range, else the default. */
export function windowMs(): number {
  let min = DEFAULT_WINDOW_MIN
  try {
    const n = Number(globalThis.localStorage?.getItem(WINDOW_SETTING))
    if (Number.isFinite(n) && n >= MIN_WINDOW_MIN && n <= MAX_WINDOW_MIN) min = n
  } catch {
    // no storage: the default
  }
  return min * 60_000
}

export type WindowOutcome = { kind: 'rejoined'; at: number; version: string | null } | { kind: 'failed'; at: number; error: string | null }

export type UpdateWindow = {
  /** The mesh engine id of the node (`''` on a lone engine). */
  peer: string
  name: string | null
  /** The version running when Update was pressed. */
  from: string | null
  /** The version being installed; `null` until known. */
  to: string | null
  startedAt: number
  /** Unix ms; past it the row reads "No word since …" and the disconnect UI is no longer held back. */
  deadline: number
  /** The engine of this device whose socket the update drops (set when the node IS the engine this device is connected to). */
  engine: string | null
  /** `update_apply` answered `restarting: true`, or its socket dropped under it: the node is on its way down. */
  acked: boolean
  settled?: WindowOutcome
}

type Begin = { name?: string | null; engine?: string | null; now?: number }

type UpdateWindowStore = {
  windows: Record<string, UpdateWindow>
  /** Bumped when a deadline passes so selectors that read the clock re-run. */
  tick: number
  /** The engine refused an owner-only update call from this viewer: the controls stay hidden (the UI has no role flag to read). */
  ownerRefused: boolean
  refuseOwner(): void
  begin(peer: string, from: string | null, to: string | null, deadline: number, opts?: Begin): void
  ack(peer: string, to?: string | null): void
  /** "Keep waiting": the window runs to `deadline` again. */
  extend(peer: string, deadline: number): void
  settle(peer: string, outcome: WindowOutcome): void
  end(peer: string): void
}

/** Whether the window still holds the disconnect UI back: not settled and not past its deadline. */
export const isOpen = (w: UpdateWindow, now: number): boolean => !w.settled && now < w.deadline

/** Whether an open window covers `engine`'s socket. */
export const engineUpdating = (windows: Record<string, UpdateWindow>, engine: string, now = Date.now()): boolean =>
  Object.values(windows).some((w) => w.engine === engine && isOpen(w, now))

function load(now: number): Record<string, UpdateWindow> {
  try {
    const raw = JSON.parse(globalThis.localStorage?.getItem(STORAGE_KEY) ?? '{}') as Record<string, UpdateWindow>
    const out: Record<string, UpdateWindow> = {}
    for (const [k, w] of Object.entries(raw)) {
      if (w && typeof w.peer === 'string' && typeof w.deadline === 'number' && !w.settled && w.deadline > now) out[k] = w
    }
    return out
  } catch {
    return {}
  }
}

export const useUpdateWindow = create<UpdateWindowStore>()((set) => {
  /** Replace window `peer` with `fn(window)`; nothing when there is none or `fn` returns it unchanged. */
  const patch = (peer: string, fn: (w: UpdateWindow) => UpdateWindow) =>
    set((s) => {
      const w = s.windows[peer]
      const next = w && fn(w)
      return !w || next === w ? s : { windows: { ...s.windows, [peer]: next! } }
    })
  return {
    windows: load(Date.now()),
    tick: 0,
    ownerRefused: false,
    refuseOwner: () => set({ ownerRefused: true }),
    begin: (peer, from, to, deadline, opts = {}) => {
      const now = opts.now ?? Date.now()
      set((s) => ({
        windows: {
          ...prune(s.windows, now),
          [peer]: { peer, name: opts.name ?? null, from, to, startedAt: now, deadline, engine: opts.engine ?? null, acked: false },
        },
      }))
    },
    ack: (peer, to) => patch(peer, (w) => ({ ...w, acked: true, to: to ?? w.to })),
    extend: (peer, deadline) => patch(peer, (w) => ({ ...w, deadline, settled: undefined })),
    settle: (peer, outcome) => patch(peer, (w) => (w.settled ? w : { ...w, settled: outcome })),
    end: (peer) =>
      set((s) => {
        if (!(peer in s.windows)) return s
        const { [peer]: _gone, ...rest } = s.windows
        return { windows: rest }
      }),
  }
})

function prune(windows: Record<string, UpdateWindow>, now: number): Record<string, UpdateWindow> {
  return Object.fromEntries(Object.entries(windows).filter(([, w]) => !w.settled || now - w.settled.at < RESULT_TTL_MS))
}

/** Whether `engine`'s socket is inside an update window right now (reactive: re-evaluates when the deadline passes). */
export function useEngineUpdating(engine: string): boolean {
  return useUpdateWindow((s) => engineUpdating(s.windows, engine))
}

// A deadline passing changes nothing in the store, so a timer bumps `tick`; open windows persist for a reload.
// A superseded timer fires too and bumps `tick` for nothing, which is harmless; `armedFor` keeps one per deadline.
let armedFor = 0
function arm(): void {
  const now = Date.now()
  const next = Math.min(Number.POSITIVE_INFINITY, ...Object.values(useUpdateWindow.getState().windows).filter((w) => isOpen(w, now)).map((w) => w.deadline))
  if (!Number.isFinite(next) || next === armedFor) return
  armedFor = next
  setTimeout(() => {
    armedFor = 0
    useUpdateWindow.setState((s) => ({ tick: s.tick + 1 }))
    arm()
  }, Math.max(0, next - now) + 1)
}
useUpdateWindow.subscribe((s, prev) => {
  if (s.windows === prev.windows) return
  arm()
  try {
    const open = Object.fromEntries(Object.entries(s.windows).filter(([, w]) => !w.settled))
    globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify(open))
  } catch {
    // no storage: the window lives for this page only
  }
})
arm()
